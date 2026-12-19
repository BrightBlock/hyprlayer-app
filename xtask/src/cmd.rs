//! External tools, run with explicit arguments (never through a shell), so an error names the command that
//! failed and what it printed to stderr, and a dry run prints what it would have run.

use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static DRY_RUN: AtomicBool = AtomicBool::new(false);

pub fn set_dry_run(on: bool) {
    DRY_RUN.store(on, Ordering::Relaxed);
}

pub fn dry_run() -> bool {
    DRY_RUN.load(Ordering::Relaxed)
}

/// One external command. `read` and `status` always run (they only look); `run` changes something, so a dry
/// run prints it instead.
#[derive(Clone)]
pub struct Cmd {
    program: String,
    args: Vec<OsString>,
    dir: Option<PathBuf>,
    envs: Vec<(String, OsString)>,
    removed: Vec<String>,
    stdin: Option<Vec<u8>>,
    secrets: Vec<String>,
    timeout: Option<Duration>,
    forward: bool,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            dir: None,
            envs: Vec::new(),
            removed: Vec::new(),
            stdin: None,
            secrets: Vec::new(),
            timeout: None,
            forward: false,
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.dir = Some(dir.as_ref().to_path_buf());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<OsString>) -> Self {
        self.envs.push((key.into(), value.into()));
        self
    }

    pub fn env_remove(mut self, key: impl Into<String>) -> Self {
        self.removed.push(key.into());
        self
    }

    /// A value that never appears in a printed command or an error, such as a password argument.
    /// Bytes for its stdin: the way to hand it a secret without putting it in argv, which `ps` shows.
    pub fn stdin(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(input.into());
        self
    }

    pub fn secret(mut self, value: impl Into<String>) -> Self {
        self.secrets.push(value.into());
        self
    }

    /// Kills it after `seconds`: a probe of a host or service that may not answer.
    pub fn timeout(mut self, seconds: u64) -> Self {
        self.timeout = Some(Duration::from_secs(seconds));
        self
    }

    pub fn forward_signals(mut self) -> Self {
        self.forward = true;
        self
    }

    pub fn program(&self) -> &str {
        &self.program
    }

    pub fn words(&self) -> Vec<String> {
        self.args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    pub fn with_args<I, S>(&self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        Self {
            args: args.into_iter().map(Into::into).collect(),
            ..self.clone()
        }
    }

    /// The command line as a person would type it, with secrets masked.
    pub fn display(&self) -> String {
        let quote = |s: &str| {
            if !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+%^".contains(c))
            {
                s.to_string()
            } else {
                format!("'{}'", s.replace('\'', r"'\''"))
            }
        };
        let line = std::iter::once(self.program.clone())
            .chain(self.args.iter().map(|a| quote(&a.to_string_lossy())))
            .collect::<Vec<_>>()
            .join(" ");
        self.redact(&line)
    }

    fn redact(&self, text: &str) -> String {
        self.secrets
            .iter()
            .filter(|s| !s.is_empty())
            .fold(text.to_string(), |acc, s| acc.replace(s.as_str(), "***"))
    }

    fn command(&self) -> Command {
        crate::cleanup::yield_to_signal();
        let mut cmd = Command::new(&self.program);
        std::env::vars_os()
            .filter_map(|(k, _)| k.into_string().ok())
            .filter(|k| set_by_cargo_run(k))
            .for_each(|k| {
                cmd.env_remove(k);
            });
        cmd.envs(crate::config::child_env()).args(&self.args);
        if let Some(dir) = &self.dir {
            cmd.current_dir(dir);
        }
        self.removed.iter().for_each(|k| {
            cmd.env_remove(k);
        });
        self.envs.iter().for_each(|(k, v)| {
            cmd.env(k, v);
        });
        cmd
    }

    fn spawn_output(&self, stdout: Stdio, stderr: Stdio) -> Result<std::process::Output> {
        let mut cmd = self.command();
        cmd.stdout(stdout).stderr(stderr);
        cmd.stdin(if self.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::inherit()
        });
        let spawned = match self.forward {
            true => crate::cleanup::spawn_forwarded(&mut cmd),
            false => cmd.spawn(),
        };
        let mut child = spawned.with_context(|| format!("could not start `{}`", self.display()))?;
        let pid = child.id();
        let output = self.wait_output(&mut child);
        if self.forward {
            crate::cleanup::reaped(pid, output.as_ref().map_or(1, |o| exit_code(o.status)));
        }
        output
    }

    fn wait_output(&self, child: &mut std::process::Child) -> Result<std::process::Output> {
        use std::io::{Read, Write};
        // The input, stdout and stderr each on a thread of their own while the wait below runs, so neither a full
        // pipe nor a child that stops reading stalls it, and the timeout holds. The writer's pipe closes when it
        // is done, so the child sees end of input.
        let writer = self
            .stdin
            .clone()
            .zip(child.stdin.take())
            .map(|(input, mut pipe)| std::thread::spawn(move || pipe.write_all(&input)));
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut buf);
                }
                buf
            })
        };
        let out = drain(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let err = drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let status = match self.timeout {
            None => child
                .wait()
                .with_context(|| format!("`{}` did not finish", self.display()))?,
            Some(limit) => {
                let deadline = Instant::now() + limit;
                loop {
                    if let Some(status) = child.try_wait()? {
                        break status;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        bail!(
                            "`{}` gave no answer in {}s",
                            self.display(),
                            limit.as_secs()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        };
        let output = std::process::Output {
            status,
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        };
        // A child that failed before reading all its input says why in its status and stderr, which the caller
        // reports; the broken pipe is only the echo of that. One that succeeded without reading it all is a fault.
        match writer.map(|w| w.join()) {
            Some(Ok(Err(e))) if output.status.success() => Err(e).with_context(|| {
                format!(
                    "`{}` exited 0 without reading all its input",
                    self.display()
                )
            }),
            _ => Ok(output),
        }
    }

    /// Runs it and returns its stdout, trimmed; fails naming the command and its stderr.
    pub fn read(&self) -> Result<String> {
        let out = self.spawn_output(Stdio::piped(), Stdio::piped())?;
        if !out.status.success() {
            bail!(
                "`{}` failed ({}): {}",
                self.display(),
                out.status,
                self.redact(String::from_utf8_lossy(&out.stderr).trim())
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    /// Runs it and returns how it ended with what it printed, for a caller that reads its exit code.
    pub fn output(&self) -> Result<std::process::Output> {
        self.spawn_output(Stdio::piped(), Stdio::piped())
    }

    /// Whether it succeeds, with its output discarded.
    pub fn status(&self) -> bool {
        self.spawn_output(Stdio::null(), Stdio::null())
            .is_ok_and(|o| o.status.success())
    }

    /// Runs it with its output shown, failing on a non-zero exit. A dry run prints it instead.
    pub fn run(&self) -> Result<()> {
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return Ok(());
        }
        self.run_always()
    }

    /// As `run` with its output kept back, and shown only when it fails: `docker build --quiet`.
    pub fn run_quiet(&self) -> Result<()> {
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return Ok(());
        }
        self.read().map(drop)
    }

    /// As `run`, and also returns what it printed, stdout and stderr together as they came, whether it
    /// succeeded or not, appending it to `report` as it comes when given. A dry run prints it and returns "".
    pub fn run_tee(&self, report: Option<&Path>) -> (Result<()>, String) {
        use std::io::{Read, Write};
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return (Ok(()), String::new());
        }
        let mut cmd = self.command();
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                return (
                    Err(anyhow::anyhow!("could not start `{}`: {e}", self.display())),
                    String::new(),
                );
            }
        };
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let report = std::sync::Arc::new(report.and_then(|path| {
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .ok()
        }));
        let tee = |pipe: Box<dyn Read + Send>, to_err: bool| {
            let (log, report) = (log.clone(), report.clone());
            std::thread::spawn(move || {
                let mut pipe = pipe;
                let mut buf = [0u8; 8192];
                while let Ok(n @ 1..) = pipe.read(&mut buf) {
                    let _ = match to_err {
                        true => std::io::stderr().write_all(&buf[..n]),
                        false => std::io::stdout().write_all(&buf[..n]),
                    };
                    let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
                    log.extend_from_slice(&buf[..n]);
                    // Under the log's lock, so the two pipes' chunks reach the report whole and in order.
                    if let Some(mut file) = report.as_ref().as_ref() {
                        let _ = file.write_all(&buf[..n]);
                    }
                }
            })
        };
        let readers = [
            tee(Box::new(child.stdout.take().expect("piped stdout")), false),
            tee(Box::new(child.stderr.take().expect("piped stderr")), true),
        ];
        let status = child.wait();
        readers.into_iter().for_each(|r| {
            let _ = r.join();
        });
        let text =
            String::from_utf8_lossy(&log.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
        let result = match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(anyhow::anyhow!("`{}` failed ({status})", self.display())),
            Err(e) => Err(anyhow::anyhow!("`{}` did not finish: {e}", self.display())),
        };
        (result, text)
    }

    /// As `run`, with stdout and stderr appended to `log` instead of shown.
    pub fn run_logged(&self, log: &std::fs::File) -> Result<()> {
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return Ok(());
        }
        let out = self.spawn_output(log.try_clone()?.into(), log.try_clone()?.into())?;
        if !out.status.success() {
            bail!("`{}` failed ({})", self.display(), out.status);
        }
        Ok(())
    }

    pub fn code(&self) -> Result<i32> {
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return Ok(0);
        }
        Ok(exit_code(
            self.spawn_output(Stdio::inherit(), Stdio::inherit())?
                .status,
        ))
    }

    pub fn code_lines(&self, mut on_line: impl FnMut(&str)) -> Result<i32> {
        use std::io::BufRead;
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return Ok(0);
        }
        let mut cmd = self.command();
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .stdin(Stdio::inherit());
        let spawned = match self.forward {
            true => crate::cleanup::spawn_forwarded(&mut cmd),
            false => cmd.spawn(),
        };
        let mut child = spawned.with_context(|| format!("could not start `{}`", self.display()))?;
        let pid = child.id();
        if let Some(stdout) = child.stdout.take() {
            std::io::BufReader::new(stdout)
                .split(b'\n')
                .map_while(std::io::Result::ok)
                .for_each(|line| on_line(&String::from_utf8_lossy(&line)));
        }
        let code = child
            .wait()
            .map(exit_code)
            .with_context(|| format!("`{}` did not finish", self.display()));
        if self.forward {
            crate::cleanup::reaped(pid, *code.as_ref().unwrap_or(&1));
        }
        code
    }

    pub fn code_logged(&self, log: &std::fs::File) -> Result<i32> {
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return Ok(0);
        }
        Ok(exit_code(
            self.spawn_output(log.try_clone()?.into(), log.try_clone()?.into())?
                .status,
        ))
    }

    /// As `run`, in a dry run too: a step that only builds or checks something local.
    pub fn run_always(&self) -> Result<()> {
        let out = self.spawn_output(Stdio::inherit(), Stdio::inherit())?;
        if !out.status.success() {
            bail!("`{}` failed ({})", self.display(), out.status);
        }
        Ok(())
    }
}

fn set_by_cargo_run(name: &str) -> bool {
    name.starts_with("CARGO_PKG_")
        || [
            "CARGO",
            "CARGO_MANIFEST_DIR",
            "CARGO_MANIFEST_PATH",
            "CARGO_MANIFEST_LINKS",
            "CARGO_CRATE_NAME",
            "CARGO_BIN_NAME",
            "CARGO_PRIMARY_PACKAGE",
            "CARGO_RUSTC_CURRENT_DIR",
        ]
        .contains(&name)
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1)
}

#[cfg(not(unix))]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

/// Whether `program` is on PATH.
pub fn have(program: &str) -> bool {
    crate::config::env_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let exe = dir.join(program);
            exe.is_file() || exe.with_extension("exe").is_file()
        })
    })
}
