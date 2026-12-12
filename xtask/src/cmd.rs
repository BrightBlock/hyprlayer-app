//! External tools, run with explicit arguments (never through a shell), so an error names the command that
//! failed and what it printed to stderr, and a dry run prints what it would have run.

use anyhow::{bail, Context, Result};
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
pub struct Cmd {
    program: String,
    args: Vec<OsString>,
    dir: Option<PathBuf>,
    envs: Vec<(String, OsString)>,
    env_removes: Vec<String>,
    stdin: Option<Vec<u8>>,
    secrets: Vec<String>,
    timeout: Option<Duration>,
}

impl Cmd {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            dir: None,
            envs: Vec::new(),
            env_removes: Vec::new(),
            stdin: None,
            secrets: Vec::new(),
            timeout: None,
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
        self.env_removes.push(key.into());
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
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        if let Some(dir) = &self.dir {
            cmd.current_dir(dir);
        }
        self.envs.iter().for_each(|(k, v)| {
            cmd.env(k, v);
        });
        self.env_removes.iter().for_each(|k| {
            cmd.env_remove(k);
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
        let mut child = cmd
            .spawn()
            .with_context(|| format!("could not start `{}`", self.display()))?;
        if let Some(input) = &self.stdin {
            use std::io::Write;
            // Dropped at the end of this statement, so the child sees end of input.
            child.stdin.take().expect("piped stdin").write_all(input)?;
        }
        let Some(limit) = self.timeout else {
            return child
                .wait_with_output()
                .with_context(|| format!("`{}` did not finish", self.display()));
        };
        // Readers on their own threads, so a full pipe never stalls the wait below.
        let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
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
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let err = drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let deadline = Instant::now() + limit;
        let status = loop {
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
        };
        Ok(std::process::Output {
            status,
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        })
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

    /// As `read`, but a failure shows the last `lines` lines of stdout and stderr together: a build tool's
    /// error is often on stdout.
    pub fn read_tail(&self, lines: usize) -> Result<String> {
        let out = self.spawn_output(Stdio::piped(), Stdio::piped())?;
        if !out.status.success() {
            let both = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let all: Vec<&str> = both.lines().filter(|l| !l.trim().is_empty()).collect();
            let tail = all[all.len().saturating_sub(lines)..].join("\n");
            bail!(
                "`{}` failed ({}); its last lines:\n{}",
                self.display(),
                out.status,
                self.redact(&tail)
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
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

    /// As `run`, in a dry run too: a step that only builds or checks something local.
    pub fn run_always(&self) -> Result<()> {
        let out = self.spawn_output(Stdio::inherit(), Stdio::inherit())?;
        if !out.status.success() {
            bail!("`{}` failed ({})", self.display(), out.status);
        }
        Ok(())
    }

    /// Runs it with stderr shown and returns stdout; a dry run prints it and returns `placeholder`.
    pub fn run_read(&self, placeholder: &str) -> Result<String> {
        if dry_run() {
            println!("  \x1b[2mwould run: {}\x1b[0m", self.display());
            return Ok(placeholder.to_string());
        }
        let out = self.spawn_output(Stdio::piped(), Stdio::inherit())?;
        if !out.status.success() {
            bail!("`{}` failed ({})", self.display(), out.status);
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }
}

/// Whether `program` is on PATH.
pub fn have(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| {
            let exe = dir.join(program);
            exe.is_file() || exe.with_extension("exe").is_file()
        })
    })
}
