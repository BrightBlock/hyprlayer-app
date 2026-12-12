//! The command lines the server builds for agents, scripts, goal checks and probes are sh syntax.
//! A login shell that speaks sh runs them itself; any other one only lends its environment to a
//! `/bin/sh` that runs the line.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::Exec;

/// Shells that take `-lc <command line>` and read the line as sh does, by family name.
const SH_SHELLS: &[&str] = &[
    "sh", "bash", "rbash", "zsh", "dash", "ksh", "mksh", "oksh", "loksh", "pdksh", "ash", "yash",
    "busybox",
];

/// Variables that describe the probe's own process, not the login environment.
const PROBE_VARS: &[&str] = &["_", "PWD", "OLDPWD", "SHLVL", "TERM", "COLUMNS", "LINES"];

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const SH: &str = "/bin/sh";

/// `bash5`, `zsh-5.9`, `bash-static`, `ksh93` and `pwsh-preview` name the shells they build.
fn family(shell: &Path) -> &str {
    let name = shell
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    name.split('-')
        .next()
        .unwrap_or(name)
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
}

/// By its own name, or else by the binary a symlink to it names.
pub fn speaks_sh(shell: &Path) -> bool {
    let sh = |shell: &Path| SH_SHELLS.contains(&family(shell));
    sh(shell) || std::fs::canonicalize(shell).is_ok_and(|target| sh(&target))
}

/// csh takes `-l` only as its sole flag, and pwsh takes `-Login` only first.
fn env_dump_args(shell: &Path, interactive: bool) -> Vec<&'static str> {
    let (login, interactive_flag, command): (&[&str], &str, &str) = match family(shell) {
        "csh" | "tcsh" => (&[], "-i", "-c"),
        "pwsh" => (&["-Login", "-NoLogo"], "-Interactive", "-Command"),
        _ => (&["-l"], "-i", "-c"),
    };
    login
        .iter()
        .copied()
        .chain(interactive.then_some(interactive_flag))
        .chain([command])
        .collect()
}

/// What a login shell's profile did to the environment it started with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
    pub path: String,
}

/// `env -0`'s output as name and value bytes, minus the probe's own variables.
fn parse_env_dump(dump: &[u8]) -> Vec<(&str, &[u8])> {
    dump.split(|&b| b == 0)
        .filter_map(|entry| {
            let at = entry.iter().position(|&b| b == b'=')?;
            let key = std::str::from_utf8(&entry[..at]).ok()?;
            (!key.is_empty()).then_some((key, &entry[at + 1..]))
        })
        .filter(|(key, _)| !PROBE_VARS.contains(key))
        .collect()
}

/// The profile's work: `after` against `before`, both `env -0` output. A value that isn't UTF-8,
/// before or after, is left as it was: pwsh rewrites one it passes on to U+FFFD.
fn env_diff(before: &[u8], after: &[u8]) -> Option<LoginEnv> {
    let before: HashMap<&str, &[u8]> = parse_env_dump(before).into_iter().collect();
    let after = parse_env_dump(after);
    let path = after
        .iter()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| std::str::from_utf8(value).ok())?
        .to_string();
    let opaque = |key: &str| {
        before
            .get(key)
            .is_some_and(|value| std::str::from_utf8(value).is_err())
    };
    let set = after
        .iter()
        .filter(|(key, value)| !opaque(key) && before.get(key) != Some(value))
        .filter_map(|(key, value)| {
            std::str::from_utf8(value)
                .ok()
                .map(|value| (key.to_string(), value.to_string()))
        })
        .collect();
    let kept: HashSet<&str> = after.iter().map(|(key, _)| *key).collect();
    let mut unset: Vec<String> = before
        .keys()
        .filter(|key| !kept.contains(*key) && !opaque(key))
        .map(|key| key.to_string())
        .collect();
    unset.sort();
    Some(LoginEnv { set, unset, path })
}

fn plain_word(dir: &Path) -> bool {
    dir.is_absolute()
        && dir.to_str().is_some_and(|s| {
            s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
        })
}

/// Somewhere the probe can write, named so that every shell reads it as one plain word.
fn dump_dir(tmpdir: Option<&Path>) -> PathBuf {
    tmpdir
        .map(Path::to_path_buf)
        .into_iter()
        .chain([std::env::temp_dir()])
        .find(|dir| plain_word(dir))
        .unwrap_or_else(|| "/tmp".into())
        .join(format!("hyprlayer-env-{}", uuid::Uuid::new_v4().simple()))
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Records the environment the login shell starts with, then becomes it.
const TRAMPOLINE: &str = r#"/usr/bin/env -0 > "$0" && exec "$@""#;

/// What `shell`'s login profile does to the environment it starts with. `launch(program)` runs
/// `program` where, how, and with what, the command line will run; `tmpdir` is a folder it can
/// write. `/bin/sh` records the environment and execs the shell, whose command,
/// `/bin/sh dump.sh`, writes `env -0` to a file: whatever the profile prints, and whatever it
/// leaves running on its stdout, never mixes with either. `interactive` reads the interactive
/// config too.
pub async fn login_env(
    launch: impl FnOnce(&Path) -> Exec,
    tmpdir: Option<&Path>,
    shell: &Path,
    interactive: bool,
) -> Option<LoginEnv> {
    let dir = dump_dir(tmpdir);
    private_dir(&dir).ok()?;
    let (before, after, script) = (dir.join("before"), dir.join("after"), dir.join("dump.sh"));
    let read = async {
        std::fs::write(
            &script,
            format!("exec /usr/bin/env -0 > {}\n", after.display()),
        )
        .ok()?;
        launch(Path::new(SH))
            .args(["-c", TRAMPOLINE])
            .arg(&before)
            .arg(shell)
            .args(env_dump_args(shell, interactive))
            .arg(format!("{SH} {}", script.display()))
            .timeout(PROBE_TIMEOUT)
            .status()
            .await
            .ok()?;
        Some((std::fs::read(&before).ok()?, std::fs::read(&after).ok()?))
    };
    let dumped = read.await;
    let _ = std::fs::remove_dir_all(&dir);
    let (before, after) = dumped?;
    env_diff(&before, &after)
}

/// A sh command line, run with the user's login environment: `env` set, then `unset` removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub unset: Vec<String>,
}

/// `shell -lc line` when `shell` speaks sh; otherwise `/bin/sh -c line` under what `shell`'s
/// profile does to `env`, read as `login_env` reads it; when that fails, `/bin/sh -lc` at least
/// reads the POSIX profile. On Windows the line is PowerShell.
pub async fn login_command(
    shell: &Path,
    line: &str,
    launch: impl FnOnce(&Path) -> Exec,
    env: Vec<(String, String)>,
) -> LoginCommand {
    let run = |program: PathBuf, flag: &str, env, unset| LoginCommand {
        program,
        args: vec![flag.into(), line.into()],
        env,
        unset,
    };
    if cfg!(windows) {
        return LoginCommand {
            program: shell.to_path_buf(),
            args: vec!["-NoProfile".into(), "-Command".into(), line.into()],
            env,
            unset: Vec::new(),
        };
    }
    if speaks_sh(shell) {
        return run(shell.to_path_buf(), "-lc", env, Vec::new());
    }
    let tmpdir = env
        .iter()
        .find(|(key, _)| key == "TMPDIR")
        .map(|(_, dir)| PathBuf::from(dir));
    match login_env(launch, tmpdir.as_deref(), shell, false).await {
        Some(login) => run(
            SH.into(),
            "-c",
            env.into_iter().chain(login.set).collect(),
            login.unset,
        ),
        None => {
            tracing::warn!(
                "login shell {} gave no environment; running sh with its own profile",
                shell.display()
            );
            run(SH.into(), "-lc", env, Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sh_family_shells_take_the_command_line_themselves_whatever_their_suffix() {
        let speaks = |shell: &str| speaks_sh(Path::new(shell));
        for shell in [
            "/bin/sh",
            "/usr/bin/bash",
            "/bin/zsh",
            "/usr/bin/dash",
            "/usr/bin/zsh-5.9",
            "/bin/zsh-static",
            "/bin/bash-static",
            "/usr/local/bin/bash5",
            "/bin/rbash",
            "/bin/ksh93",
        ] {
            assert!(speaks(shell), "{shell}");
        }
        for shell in [
            "/usr/bin/fish",
            "/bin/tcsh",
            "/bin/csh",
            "/opt/homebrew/bin/nu",
            "/usr/local/bin/pwsh",
            "/usr/bin/elvish",
            "",
        ] {
            assert!(!speaks(shell), "{shell}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_an_sh_shell_speaks_sh() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("my-login-shell");
        std::os::unix::fs::symlink("/bin/sh", &link).unwrap();
        assert!(speaks_sh(&link));
    }

    #[test]
    fn each_shell_family_dumps_its_env_with_flags_it_takes() {
        let args = |shell: &str, interactive| env_dump_args(Path::new(shell), interactive);
        assert_eq!(args("/usr/bin/fish", false), ["-l", "-c"]);
        assert_eq!(args("/usr/bin/fish", true), ["-l", "-i", "-c"]);
        assert_eq!(args("/usr/bin/nu", false), ["-l", "-c"]);
        assert_eq!(args("/bin/zsh", true), ["-l", "-i", "-c"]);
        assert_eq!(args("/bin/tcsh", false), ["-c"]);
        assert_eq!(args("/bin/tcsh", true), ["-i", "-c"]);
        assert_eq!(
            args("/usr/local/bin/pwsh", false),
            ["-Login", "-NoLogo", "-Command"]
        );
        assert_eq!(
            args("/usr/local/bin/pwsh-preview", true),
            ["-Login", "-NoLogo", "-Interactive", "-Command"]
        );
    }

    #[test]
    fn the_diff_sets_what_the_profile_changed_and_unsets_what_it_removed() {
        let before = b"PATH=/usr/bin\0KEEP=same\0GONE=x\0SHLVL=1\0";
        let after = b"PATH=/mise/shims:/usr/bin\0KEEP=same\0MULTI=one\ntwo\0EQ=a=b\0SHLVL=2\0_=/usr/bin/env\0PWD=/x\0TERM=dumb\0";
        assert_eq!(
            env_diff(before, after),
            Some(LoginEnv {
                set: vec![
                    ("PATH".into(), "/mise/shims:/usr/bin".into()),
                    ("MULTI".into(), "one\ntwo".into()),
                    ("EQ".into(), "a=b".into()),
                ],
                unset: vec!["GONE".into()],
                path: "/mise/shims:/usr/bin".into(),
            })
        );
    }

    #[test]
    fn a_value_that_isnt_utf8_is_left_as_it_was() {
        let before = b"PATH=/usr/bin\0RAW=caf\xe9\0RAW2=\xff\0";
        let after = "PATH=/usr/bin\0RAW=caf\u{fffd}\0NEW=\u{fffd}\0";
        let diff = env_diff(before, after.as_bytes()).unwrap();
        assert_eq!(diff.set, vec![("NEW".into(), "\u{fffd}".into())]);
        assert!(diff.unset.is_empty(), "{:?}", diff.unset);
    }

    #[test]
    fn a_dump_without_path_is_no_environment() {
        assert_eq!(env_diff(b"", b"HOME=/h\0"), None);
    }

    #[test]
    fn the_dump_dir_is_one_plain_word() {
        let dir = dump_dir(Some(Path::new("/var/my tmp")));
        assert!(plain_word(dir.parent().unwrap()), "{}", dir.display());
        let dir = dump_dir(Some(Path::new("/scratch/tmp")));
        assert_eq!(dir.parent().unwrap(), Path::new("/scratch/tmp"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_sh_login_shell_runs_the_line_itself() {
        let env = vec![("A".to_string(), "1".to_string())];
        let cmd = login_command(
            Path::new("/bin/zsh"),
            "echo hi",
            |_| unreachable!("an sh shell needs no probe"),
            env.clone(),
        )
        .await;
        assert_eq!(
            cmd,
            LoginCommand {
                program: "/bin/zsh".into(),
                args: vec!["-lc".into(), "echo hi".into()],
                env,
                unset: Vec::new(),
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shell_that_gives_no_environment_leaves_sh_its_own_profile() {
        let env = vec![("A".to_string(), "1".to_string())];
        let shell = Path::new("/nonexistent/fish");
        let cmd = login_command(
            shell,
            "echo hi",
            |program: &Path| Exec::new(program),
            env.clone(),
        )
        .await;
        assert_eq!(
            cmd,
            LoginCommand {
                program: SH.into(),
                args: vec!["-lc".into(), "echo hi".into()],
                env,
                unset: Vec::new(),
            }
        );
    }
}
