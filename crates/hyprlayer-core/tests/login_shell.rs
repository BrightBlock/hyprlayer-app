#![cfg(unix)]
//! An sh command line, run for a user whose login shell is not sh, still runs as sh and still
//! sees what that shell's profile does. The shells: `HYPRLAYER_TEST_LOGIN_SHELL`, a static fish at
//! `~/.cache/pr432/shells/fish-dl/fish`, and fish, nu, tcsh, csh or pwsh on PATH. A test whose
//! shell is missing says so and passes.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hyprlayer_core::process::login_shell::{login_command, speaks_sh, LoginCommand};
use hyprlayer_core::process::Exec;

const CANDIDATES: &[&str] = &["fish", "nu", "tcsh", "csh", "pwsh"];

fn runs(shell: &Path) -> bool {
    std::process::Command::new(shell)
        .args(["-c", "exit 0"])
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success())
}

fn non_sh_shells() -> Vec<PathBuf> {
    let mut shells: Vec<PathBuf> = std::env::var_os("HYPRLAYER_TEST_LOGIN_SHELL")
        .map(PathBuf::from)
        .into_iter()
        .chain(
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".cache/pr432/shells/fish-dl/fish")),
        )
        .chain(CANDIDATES.iter().filter_map(|name| which::which(name).ok()))
        .filter(|shell| !speaks_sh(shell) && runs(shell))
        .collect();
    shells.dedup();
    shells
}

fn name(shell: &Path) -> String {
    let name = shell.file_name().unwrap().to_string_lossy();
    name.strip_suffix("-preview").unwrap_or(&name).to_string()
}

fn fish() -> Option<PathBuf> {
    let fish = non_sh_shells()
        .into_iter()
        .find(|shell| name(shell) == "fish");
    if fish.is_none() {
        eprintln!("skipped: no fish here");
    }
    fish
}

/// Each shell's profile exports `FROM_PROFILE`, then `extra` for fish.
fn home_with(fish_extra: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let files = [
        (
            ".config/fish/config.fish",
            format!("set -gx FROM_PROFILE fish\n{fish_extra}"),
        ),
        (
            ".config/nushell/env.nu",
            "$env.FROM_PROFILE = 'nu'\n".into(),
        ),
        (".config/nushell/config.nu", String::new()),
        (".tcshrc", "setenv FROM_PROFILE tcsh\n".into()),
        (".cshrc", "setenv FROM_PROFILE csh\n".into()),
        (
            ".config/powershell/Microsoft.PowerShell_profile.ps1",
            "$env:FROM_PROFILE = 'pwsh'\n".into(),
        ),
    ];
    for (path, body) in files {
        let path = home.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    home
}

fn caller_env(home: &Path) -> Vec<(String, String)> {
    let home = home.display().to_string();
    vec![
        ("HOME".to_string(), home.clone()),
        ("XDG_CONFIG_HOME".to_string(), format!("{home}/.config")),
        ("XDG_DATA_HOME".to_string(), format!("{home}/.local/share")),
        ("FROM_CALLER".to_string(), "caller".to_string()),
    ]
}

async fn command(shell: &Path, home: &Path, cwd: &Path, line: &str) -> LoginCommand {
    let env = caller_env(home);
    let probe_env = env.clone();
    let launch = |program: &Path| Exec::new(program).cwd(cwd).envs(probe_env);
    login_command(shell, line, launch, env).await
}

/// Runs `cmd` the way the server does, over an inherited `RAW` that isn't UTF-8.
async fn run(cmd: LoginCommand, cwd: &Path) -> Vec<u8> {
    let mut child = tokio::process::Command::new(cmd.program);
    child
        .args(cmd.args)
        .current_dir(cwd)
        .env("RAW", OsString::from_vec(b"caf\xe9".to_vec()))
        .envs(cmd.env)
        .stdin(std::process::Stdio::null());
    for key in cmd.unset {
        child.env_remove(key);
    }
    let out = child.output().await.unwrap();
    assert!(out.status.success(), "{out:?}");
    out.stdout
}

#[tokio::test]
async fn a_non_sh_login_shell_lends_its_environment_to_sh() {
    let shells = non_sh_shells();
    if shells.is_empty() {
        eprintln!("skipped: no fish, nu, tcsh, csh or pwsh runs here");
        return;
    }
    let home = home_with("");
    let cwd = tempfile::tempdir().unwrap();
    let line = r#"set -e; x='it'\''s'; if [ "$x" = "it's" ]; then printf '%s|%s|%s|%s' "$x" "$FROM_CALLER" "${FROM_PROFILE:-none}" "$(pwd -P)"; fi"#;
    for shell in shells {
        let cmd = command(&shell, home.path(), cwd.path(), line).await;
        assert_eq!(cmd.program, PathBuf::from("/bin/sh"), "{}", shell.display());
        assert_eq!(cmd.args, ["-c", line]);
        let out = String::from_utf8(run(cmd, cwd.path()).await).unwrap();
        assert_eq!(
            out,
            format!(
                "it's|caller|{}|{}",
                name(&shell),
                cwd.path().canonicalize().unwrap().display()
            ),
            "{}",
            shell.display()
        );
    }
}

/// pwsh passes such a value on as U+FFFD; the line must still get the bytes it inherits.
#[tokio::test]
async fn an_inherited_value_that_isnt_utf8_reaches_the_line_intact() {
    let home = home_with("");
    for shell in non_sh_shells() {
        let env = caller_env(home.path());
        let probe_env = env.clone();
        let launch = |program: &Path| {
            Exec::new(program)
                .cwd(home.path())
                .env("RAW", OsString::from_vec(b"caf\xe9".to_vec()))
                .envs(probe_env)
        };
        let cmd = login_command(&shell, r#"printf %s "$RAW""#, launch, env).await;
        assert_eq!(
            run(cmd, home.path()).await,
            b"caf\xe9",
            "{}",
            shell.display()
        );
    }
}

/// `set_color normal` prints an escape with no newline, right before whatever runs next.
#[tokio::test]
async fn a_colour_banner_in_the_profile_loses_no_variable() {
    let Some(fish) = fish() else { return };
    let keys = |cmd: LoginCommand| {
        let mut keys: Vec<String> = cmd.env.into_iter().map(|(key, _)| key).collect();
        keys.sort();
        keys
    };
    let quiet = home_with("");
    let chatty = home_with("set_color green; echo welcome; set_color normal\n");
    let want = keys(command(&fish, quiet.path(), quiet.path(), "true").await);
    let got = command(&fish, chatty.path(), chatty.path(), "true").await;
    assert_eq!(got.args[0], "-c");
    assert_eq!(keys(got), want);
}

/// The job keeps the probe's stdout open; the probe must not wait for it.
#[tokio::test]
async fn a_background_job_in_the_profile_costs_no_wait() {
    let Some(fish) = fish() else { return };
    let home = home_with("sleep 40 &\n");
    let started = Instant::now();
    let cmd = command(
        &fish,
        home.path(),
        home.path(),
        r#"printf %s "$FROM_PROFILE""#,
    )
    .await;
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
    assert_eq!(cmd.args[0], "-c");
    assert_eq!(run(cmd, home.path()).await, b"fish");
}

#[tokio::test]
async fn a_variable_the_profile_unsets_stays_unset() {
    let Some(fish) = fish() else { return };
    let home = home_with("set -e FROM_CALLER\n");
    let line = r#"printf %s "${FROM_CALLER-unset}""#;
    let cmd = command(&fish, home.path(), home.path(), line).await;
    assert_eq!(run(cmd, home.path()).await, b"unset");
}

/// main's behaviour, which every sh login shell keeps.
#[tokio::test]
async fn a_variable_an_sh_profile_unsets_stays_unset() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".bash_profile"), "unset FROM_CALLER\n").unwrap();
    let line = r#"printf %s "${FROM_CALLER-unset}""#;
    let cmd = command(Path::new("/bin/bash"), home.path(), home.path(), line).await;
    assert_eq!(run(cmd, home.path()).await, b"unset");
}

/// A versioned name still runs the line itself, with the functions its profile defines.
#[tokio::test]
async fn a_versioned_bash_still_runs_the_line_itself() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join(".bash_profile"),
        "greet() { printf hello; }\n",
    )
    .unwrap();
    let shell = home.path().join("bash5");
    std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
    let cmd = command(&shell, home.path(), home.path(), "greet").await;
    assert_eq!(cmd.program, shell);
    assert_eq!(run(cmd, home.path()).await, b"hello");
}
