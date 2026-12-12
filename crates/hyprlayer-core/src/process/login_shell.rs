//! The command lines the server builds for agents, scripts, goal checks and probes are sh syntax.
//! A login shell that speaks sh runs them itself; any other one only lends its environment, read
//! with a command every shell parses alike, to a `/bin/sh` that runs the line.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::Exec;

/// Shells that take `-lc <command line>` and read the line as sh does.
const SH_SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "ksh93", "mksh", "oksh", "loksh", "pdksh", "ash", "yash",
    "busybox",
];

/// Variables that describe the probe's own process, not the login environment.
const PROBE_VARS: &[&str] = &["_", "PWD", "OLDPWD", "SHLVL", "TERM", "COLUMNS", "LINES"];

const ENV_DUMP: &str = "/usr/bin/env -0";
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const SH: &str = "/bin/sh";

fn shell_name(shell: &Path) -> &str {
    shell
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

pub fn speaks_sh(shell: &Path) -> bool {
    SH_SHELLS.contains(&shell_name(shell))
}

/// csh takes `-l` only as its sole flag, and pwsh takes `-Login` only first.
fn env_dump_args(shell: &Path) -> &'static [&'static str] {
    match shell_name(shell) {
        "csh" | "tcsh" => &["-c", ENV_DUMP],
        "pwsh" | "pwsh-preview" => &["-Login", "-NoLogo", "-Command", ENV_DUMP],
        _ => &["-l", "-c", ENV_DUMP],
    }
}

/// `env -0`'s output; a profile that prints to stdout leaves its text before the first name.
fn parse_env_dump(dump: &str) -> Vec<(String, String)> {
    dump.split('\0')
        .filter_map(|entry| entry.split_once('='))
        .map(|(key, value)| (key.rsplit('\n').next().unwrap_or(key), value))
        .filter(|(key, _)| !key.is_empty() && !PROBE_VARS.contains(key))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// The environment `shell`'s login profile leaves, with `probe` already set up to run `shell`
/// where, and with what, the command line will run.
pub async fn login_env(probe: Exec, shell: &Path) -> Option<Vec<(String, String)>> {
    let out = probe
        .args(env_dump_args(shell))
        .timeout(PROBE_TIMEOUT)
        .run_unchecked()
        .await
        .ok()
        .filter(|out| out.exit_code == Some(0))?;
    Some(parse_env_dump(&out.stdout)).filter(|env| env.iter().any(|(key, _)| key == "PATH"))
}

/// A sh command line, run with the user's login environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// `shell -lc line` when `shell` speaks sh; otherwise `/bin/sh -c line` under the environment
/// `shell`'s profile leaves. `probe` runs `shell` with the cwd and `env` the line gets; when it
/// fails, `/bin/sh -lc` at least reads the POSIX profile. On Windows the line is PowerShell.
pub async fn login_command(
    shell: &Path,
    line: &str,
    probe: Exec,
    env: Vec<(String, String)>,
) -> LoginCommand {
    if cfg!(windows) {
        return LoginCommand {
            program: shell.to_path_buf(),
            args: vec!["-NoProfile".into(), "-Command".into(), line.into()],
            env,
        };
    }
    if speaks_sh(shell) {
        return LoginCommand {
            program: shell.to_path_buf(),
            args: vec!["-lc".into(), line.into()],
            env,
        };
    }
    match login_env(probe, shell).await {
        Some(login) => LoginCommand {
            program: SH.into(),
            args: vec!["-c".into(), line.into()],
            env: login,
        },
        None => {
            tracing::warn!(
                "login shell {} gave no environment; running sh with its own profile",
                shell.display()
            );
            LoginCommand {
                program: SH.into(),
                args: vec!["-lc".into(), line.into()],
                env,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sh_family_shells_take_the_command_line_themselves() {
        let speaks = |shell: &str| speaks_sh(Path::new(shell));
        assert!(speaks("/bin/sh"));
        assert!(speaks("/usr/bin/bash"));
        assert!(speaks("/bin/zsh"));
        assert!(speaks("/usr/bin/dash"));
        assert!(!speaks("/usr/bin/fish"));
        assert!(!speaks("/bin/tcsh"));
        assert!(!speaks("/bin/csh"));
        assert!(!speaks("/opt/homebrew/bin/nu"));
        assert!(!speaks("/usr/local/bin/pwsh"));
        assert!(!speaks("/usr/bin/elvish"));
        assert!(!speaks(""));
    }

    #[test]
    fn each_shell_family_dumps_its_env_with_flags_it_takes() {
        let args = |shell: &str| env_dump_args(Path::new(shell)).to_vec();
        assert_eq!(args("/usr/bin/fish"), ["-l", "-c", ENV_DUMP]);
        assert_eq!(args("/usr/bin/nu"), ["-l", "-c", ENV_DUMP]);
        assert_eq!(args("/bin/tcsh"), ["-c", ENV_DUMP]);
        assert_eq!(
            args("/usr/local/bin/pwsh"),
            ["-Login", "-NoLogo", "-Command", ENV_DUMP]
        );
    }

    #[test]
    fn env_dump_keeps_values_whole_and_drops_probe_vars_and_profile_chatter() {
        let dump = "Welcome back!\nPATH=/a:/b\0MULTI=one\ntwo\0EQ=a=b\0SHLVL=2\0_=/usr/bin/env\0PWD=/x\0TERM=dumb\0";
        assert_eq!(
            parse_env_dump(dump),
            vec![
                ("PATH".to_string(), "/a:/b".to_string()),
                ("MULTI".to_string(), "one\ntwo".to_string()),
                ("EQ".to_string(), "a=b".to_string()),
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_sh_login_shell_runs_the_line_itself() {
        let env = vec![("A".to_string(), "1".to_string())];
        let cmd = login_command(
            Path::new("/bin/zsh"),
            "echo hi",
            Exec::new("/nonexistent"),
            env.clone(),
        )
        .await;
        assert_eq!(
            cmd,
            LoginCommand {
                program: "/bin/zsh".into(),
                args: vec!["-lc".into(), "echo hi".into()],
                env,
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shell_that_gives_no_environment_leaves_sh_its_own_profile() {
        let env = vec![("A".to_string(), "1".to_string())];
        let shell = Path::new("/nonexistent/fish");
        let cmd = login_command(shell, "echo hi", Exec::new(shell), env.clone()).await;
        assert_eq!(
            cmd,
            LoginCommand {
                program: SH.into(),
                args: vec!["-lc".into(), "echo hi".into()],
                env,
            }
        );
    }
}
