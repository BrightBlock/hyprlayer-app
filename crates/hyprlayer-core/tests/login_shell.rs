#![cfg(unix)]
//! An sh command line, run for a user whose login shell is not sh, still runs as sh and still
//! sees what that shell's profile does. The shells: `HYPRLAYER_TEST_LOGIN_SHELL`, a static fish at
//! `~/.cache/pr432/shells/fish-dl/fish`, and fish, tcsh, csh or pwsh on PATH. A test whose shell
//! is missing says so and passes.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hyprlayer_core::process::login_shell::{login_command, speaks_sh, LoginCommand};

const CANDIDATES: &[&str] = &["fish", "tcsh", "csh", "pwsh"];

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
    if shells.is_empty() {
        eprintln!("skipped: no fish, tcsh, csh or pwsh runs here");
    }
    shells
}

fn name(shell: &Path) -> String {
    let name = shell.file_name().unwrap().to_string_lossy();
    name.strip_suffix("-preview").unwrap_or(&name).to_string()
}

/// The `FROM_PROFILE` each shell's profile sets; some systems' csh is tcsh, which reads
/// `.tcshrc` first, so both set the same.
fn profile_value(shell: &Path) -> String {
    match name(shell).as_str() {
        "tcsh" => "csh".to_string(),
        other => other.to_string(),
    }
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

/// Each shell's profile exports `FROM_PROFILE`, then `fish_extra` for fish.
fn home_with(fish_extra: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let files = [
        (
            ".config/fish/config.fish",
            format!("set -gx FROM_PROFILE fish\n{fish_extra}"),
        ),
        (".tcshrc", "setenv FROM_PROFILE csh\n".into()),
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

/// Runs `line` the way the server does: the login command, the caller's env on top of an
/// inherited `RAW` that isn't UTF-8, stdin closed.
async fn run_with(
    shell: &Path,
    home: &Path,
    cwd: &Path,
    line: &str,
    env: Vec<(String, String)>,
) -> std::process::Output {
    let LoginCommand { program, args } = login_command(shell, line, false);
    tokio::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("RAW", OsString::from_vec(b"caf\xe9".to_vec()))
        .envs(caller_env(home))
        .envs(env)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .unwrap()
}

async fn run(shell: &Path, home: &Path, line: &str) -> Vec<u8> {
    let out = run_with(shell, home, home, line, Vec::new()).await;
    assert!(out.status.success(), "{}: {out:?}", shell.display());
    out.stdout
}

#[tokio::test]
async fn a_non_sh_login_shell_reads_its_profile_then_runs_the_line_in_sh() {
    let home = home_with("");
    let cwd = tempfile::tempdir().unwrap();
    let line = r#"set -e; x='it'\''s "q" $HOME !x'; [ "$x" = 'it'"'"'s "q" $HOME !x' ]
printf '%s|%s|%s|%s|%s' "$x" "$FROM_CALLER" "${FROM_PROFILE:-none}" "$(pwd -P)" "$(basename "$(ps -o comm= -p $$)")"
exit 3"#;
    for shell in non_sh_shells() {
        let out = run_with(&shell, home.path(), cwd.path(), line, Vec::new()).await;
        assert_eq!(out.status.code(), Some(3), "{}: {out:?}", shell.display());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!(
                r#"it's "q" $HOME !x|caller|{}|{}|sh"#,
                profile_value(&shell),
                cwd.path().canonicalize().unwrap().display()
            ),
            "{}",
            shell.display()
        );
    }
}

/// pwsh's exec rewrites such a value to U+FFFD (.NET holds the environment as strings): a
/// known pwsh limit, so it is left out here.
#[tokio::test]
async fn an_inherited_value_that_isnt_utf8_reaches_the_line_intact() {
    let home = home_with("");
    for shell in non_sh_shells().into_iter().filter(|s| name(s) != "pwsh") {
        let out = run(&shell, home.path(), r#"printf %s "$RAW""#).await;
        assert_eq!(out, b"caf\xe9", "{}", shell.display());
    }
}

/// A banner prints first, as a bash profile's does under main; the line's own output follows
/// whole.
#[tokio::test]
async fn a_colour_banner_in_the_profile_leaves_the_line_whole() {
    let Some(fish) = fish() else { return };
    let home = home_with("set_color green; echo welcome; set_color normal\n");
    let out = run(&fish, home.path(), r#"printf '<%s>' "$FROM_PROFILE""#).await;
    assert!(
        String::from_utf8_lossy(&out).ends_with("<fish>"),
        "{:?}",
        String::from_utf8_lossy(&out)
    );
}

#[tokio::test]
async fn a_variable_the_profile_unsets_stays_unset() {
    let Some(fish) = fish() else { return };
    let home = home_with("set -e FROM_CALLER\n");
    let out = run(&fish, home.path(), r#"printf %s "${FROM_CALLER-unset}""#).await;
    assert_eq!(out, b"unset");
}

/// main's behaviour, which every sh login shell keeps.
#[tokio::test]
async fn a_variable_an_sh_profile_unsets_stays_unset() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(".bash_profile"), "unset FROM_CALLER\n").unwrap();
    let out = run(
        Path::new("/bin/bash"),
        home.path(),
        r#"printf %s "${FROM_CALLER-unset}""#,
    )
    .await;
    assert_eq!(out, b"unset");
}

/// Odd names, empty values and the server's own variables the caller sets reach the line as set.
#[tokio::test]
async fn the_callers_variables_reach_the_line_as_set() {
    let home = home_with("");
    let extra = [
        ("EMPTY", ""),
        ("we-ird", "1"),
        ("do.t", "2"),
        ("HYPRLAYER_AGENT_ID", "abc"),
        ("HYPRLAYER_SESSION_ID", "s1"),
        ("TERM", "xterm-256color"),
        ("COLUMNS", "120"),
        ("CDPATH", ".:/y"),
        ("PATH2", "/a::/b"),
    ];
    let env: Vec<(String, String)> = extra
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    for shell in non_sh_shells() {
        let out = run_with(&shell, home.path(), home.path(), "env -0", env.clone()).await;
        let seen: Vec<(String, String)> = out
            .stdout
            .split(|&b| b == 0)
            .filter_map(|entry| {
                let entry = String::from_utf8_lossy(entry);
                entry
                    .split_once('=')
                    .map(|(key, value)| (key.to_string(), value.to_string()))
            })
            .collect();
        let lost: Vec<&str> = extra
            .iter()
            .filter(|(key, value)| !seen.iter().any(|(k, v)| k == key && v == value))
            .map(|(key, _)| *key)
            .collect();
        assert!(
            lost.is_empty(),
            "{}: lost or changed {lost:?}",
            shell.display()
        );
    }
}

/// A profile job holding stdout keeps a captured run waiting, for fish as for bash under main.
#[tokio::test]
async fn a_background_job_in_the_profile_holds_output_as_it_does_for_bash() {
    let Some(fish) = fish() else { return };
    let home = home_with("sleep 2 &\n");
    std::fs::write(home.path().join(".bash_profile"), "sleep 2 &\n").unwrap();
    let took = |shell: PathBuf| {
        let home = home.path().to_path_buf();
        async move {
            let started = Instant::now();
            run(&shell, &home, "true").await;
            started.elapsed()
        }
    };
    let bash = took(PathBuf::from("/bin/bash")).await;
    let fish = took(fish).await;
    assert!(bash >= Duration::from_secs(2), "bash took {bash:?}");
    assert!(
        fish >= Duration::from_secs(2) && fish < bash + Duration::from_secs(1),
        "fish took {fish:?}, bash {bash:?}"
    );
}

/// `exec bash` at the end of config.fish ends the run as `exec bash` in a .bash_profile does
/// under main: the profile never hands over.
#[tokio::test]
async fn a_profile_that_execs_another_shell_ends_like_bashs() {
    let Some(fish) = fish() else { return };
    let home = home_with("exec /bin/bash\n");
    std::fs::write(home.path().join(".bash_profile"), "exec /bin/bash\n").unwrap();
    let line = "printf ran";
    let bash = run_with(
        Path::new("/bin/bash"),
        home.path(),
        home.path(),
        line,
        vec![],
    )
    .await;
    let fish = run_with(&fish, home.path(), home.path(), line, vec![]).await;
    assert_eq!(
        (bash.stdout.is_empty(), bash.status.success()),
        (fish.stdout.is_empty(), fish.status.success()),
        "bash {bash:?}, fish {fish:?}"
    );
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
    assert_eq!(login_command(&shell, "greet", false).program, shell);
    assert_eq!(run(&shell, home.path(), "greet").await, b"hello");
}

/// `yes`'s own exit status once `head` has gone: 141 when SIGPIPE kills it, as under bash, and 1
/// when the line inherited SIGPIPE ignored (pwsh's .NET ignores it, and exec passes that on).
const YES_STATUS: &str =
    r#"s=$( { { yes; echo $? >&3; } | head -n 1 >/dev/null; } 2>/dev/null 3>&1 ); printf %s "$s""#;

#[tokio::test]
async fn the_line_starts_with_the_signal_dispositions_bash_gives_it() {
    let home = home_with("");
    let bash = run(Path::new("/bin/bash"), home.path(), YES_STATUS).await;
    assert_eq!(bash, b"141");
    for shell in non_sh_shells() {
        let out = run(&shell, home.path(), YES_STATUS).await;
        assert_eq!(String::from_utf8_lossy(&out), "141", "{}", shell.display());
    }
}

/// `bash -lc ''` runs the profile and nothing else.
#[tokio::test]
async fn an_empty_line_is_a_no_op() {
    let home = home_with("");
    for shell in non_sh_shells() {
        let out = run_with(&shell, home.path(), home.path(), "", Vec::new()).await;
        assert!(
            out.status.success() && out.stdout.is_empty(),
            "{}: {out:?}",
            shell.display()
        );
    }
}

/// A profile that defines its own `exec`, `Switch-Process`, `perl` or `source` still hands the
/// line on.
#[tokio::test]
async fn a_profile_cannot_shadow_the_hand_off() {
    let home = home_with("");
    let write = |path: &str, body: &str| std::fs::write(home.path().join(path), body).unwrap();
    write(
        ".config/powershell/Microsoft.PowerShell_profile.ps1",
        "function exec { 'HIJACK' }\nfunction perl { 'HIJACK' }\n\
         Set-Alias -Name Switch-Process -Value Write-Output\n\
         Set-Alias -Name Microsoft.PowerShell.Core\\Switch-Process -Value Write-Output\n",
    );
    let csh_rc = "alias exec echo HIJACK\nalias source echo HIJACK\nalias if echo HIJACK\n";
    write(".tcshrc", csh_rc);
    write(".cshrc", csh_rc);
    for shell in non_sh_shells() {
        let out = run(&shell, home.path(), "printf ran").await;
        assert_eq!(String::from_utf8_lossy(&out), "ran", "{}", shell.display());
    }
}
