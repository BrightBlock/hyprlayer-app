#![cfg(unix)]
//! An sh command line, run for a user whose login shell is not sh, still runs as sh and still
//! sees what that shell's profile sets. Skips when no such shell is installed;
//! `HYPRLAYER_TEST_LOGIN_SHELL` names one that isn't on PATH.

use std::path::{Path, PathBuf};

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
    std::env::var_os("HYPRLAYER_TEST_LOGIN_SHELL")
        .map(PathBuf::from)
        .into_iter()
        .chain(CANDIDATES.iter().filter_map(|name| which::which(name).ok()))
        .filter(|shell| !speaks_sh(shell) && runs(shell))
        .collect()
}

/// Each shell's profile exports `FROM_PROFILE`, so the line can show it ran under that profile.
fn write_profiles(home: &Path) {
    let files = [
        (".config/fish/config.fish", "set -gx FROM_PROFILE fish\n"),
        (".config/nushell/env.nu", "$env.FROM_PROFILE = 'nu'\n"),
        (".config/nushell/config.nu", ""),
        (".tcshrc", "setenv FROM_PROFILE tcsh\n"),
        (".cshrc", "setenv FROM_PROFILE csh\n"),
        (
            ".config/powershell/Microsoft.PowerShell_profile.ps1",
            "$env:FROM_PROFILE = 'pwsh'\n",
        ),
    ];
    for (path, body) in files {
        let path = home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
}

#[tokio::test]
async fn a_non_sh_login_shell_lends_its_environment_to_sh() {
    let shells = non_sh_shells();
    if shells.is_empty() {
        eprintln!("skipped: no fish, nu, tcsh, csh or pwsh runs here");
        return;
    }
    let home = tempfile::tempdir().unwrap();
    write_profiles(home.path());
    let cwd = tempfile::tempdir().unwrap();
    let line = r#"set -e; x='it'\''s'; if [ "$x" = "it's" ]; then printf '%s|%s|%s|%s' "$x" "$FROM_CALLER" "${FROM_PROFILE:-none}" "$(pwd -P)"; fi"#;
    let env = vec![
        ("HOME".to_string(), home.path().display().to_string()),
        (
            "XDG_CONFIG_HOME".to_string(),
            home.path().join(".config").display().to_string(),
        ),
        ("FROM_CALLER".to_string(), "caller".to_string()),
    ];
    for shell in shells {
        let probe = Exec::new(&shell).cwd(cwd.path()).envs(env.clone());
        let LoginCommand {
            program,
            args,
            env: login,
        } = login_command(&shell, line, probe, env.clone()).await;
        assert_eq!(program, PathBuf::from("/bin/sh"), "{}", shell.display());
        assert_eq!(args, ["-c", line]);
        let out = Exec::new(program)
            .args(args)
            .cwd(cwd.path())
            .envs(login)
            .run()
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", shell.display()));
        let name = shell.file_name().unwrap().to_string_lossy();
        let name = name.strip_suffix("-preview").unwrap_or(&name);
        assert_eq!(
            out.stdout,
            format!(
                "it's|caller|{name}|{}",
                cwd.path().canonicalize().unwrap().display()
            ),
            "{}",
            shell.display()
        );
    }
}
