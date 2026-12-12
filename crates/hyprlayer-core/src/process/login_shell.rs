//! The command lines the server builds for agents, scripts, goal checks and probes are sh syntax.
//! A login shell that speaks sh runs one itself. fish, csh, tcsh and pwsh read their profile, then
//! exec `/bin/sh -c` on the line, which reaches them as an argument: it never meets their syntax,
//! and `/bin/sh` inherits whatever the profile set.

use std::path::{Path, PathBuf};

/// Shells that take `-lc <command line>` and read the line as sh does, by family name.
const SH_SHELLS: &[&str] = &[
    "sh", "bash", "rbash", "zsh", "dash", "ksh", "mksh", "oksh", "loksh", "pdksh", "ash", "yash",
    "busybox",
];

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

/// The arguments that make a non-sh `shell` read its login profile (and with `interactive`, its
/// interactive config), then exec sh on `line`. `None` for a shell whose way of passing an
/// argument to `-c` is unknown. csh takes `-l` only as its sole flag, so it reads its rc files
/// but not `.login`; pwsh takes `-Login` only first, and `-CommandWithArgs` from 7.4.
fn exec_sh_args(shell: &Path, line: &str, interactive: bool) -> Option<Vec<String>> {
    let (flags, interactive_flag, exec): (&[&str], &str, [&str; 2]) = match family(shell) {
        "fish" => (&["-l"], "-i", ["-c", "exec /bin/sh -c $argv[1]"]),
        "csh" | "tcsh" => (&[], "-i", ["-c", "exec /bin/sh -c $argv[1]:q"]),
        "pwsh" => (
            &["-Login", "-NoLogo"],
            "-Interactive",
            ["-CommandWithArgs", "exec /bin/sh -c $args[0]"],
        ),
        _ => return None,
    };
    Some(
        flags
            .iter()
            .copied()
            .chain(interactive.then_some(interactive_flag))
            .chain(exec)
            .chain([line])
            .map(str::to_string)
            .collect(),
    )
}

/// A sh command line, run under the user's login profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// `line` run by `shell` after its login profile; on Windows the line is PowerShell. A shell that
/// can't hand the line on gets `/bin/sh -lc`, which reads the POSIX profile.
pub fn login_command(shell: &Path, line: &str, interactive: bool) -> LoginCommand {
    let sh_flag = if interactive { "-lic" } else { "-lc" };
    let run = |program: &Path, args: Vec<String>| LoginCommand {
        program: program.to_path_buf(),
        args,
    };
    if cfg!(windows) {
        return run(
            shell,
            vec!["-NoProfile".into(), "-Command".into(), line.into()],
        );
    }
    if speaks_sh(shell) {
        return run(shell, vec![sh_flag.into(), line.into()]);
    }
    exec_sh_args(shell, line, interactive).map_or_else(
        || run(Path::new(SH), vec![sh_flag.into(), line.into()]),
        |args| run(shell, args),
    )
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

    #[cfg(unix)]
    #[test]
    fn each_shell_gets_the_line_as_an_argument_it_hands_to_sh() {
        let line = "echo 'a b'";
        let cmd = |shell: &str, interactive| login_command(Path::new(shell), line, interactive);
        let run = |program: &str, args: &[&str]| LoginCommand {
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        };
        assert_eq!(cmd("/bin/zsh", false), run("/bin/zsh", &["-lc", line]));
        assert_eq!(cmd("/bin/zsh", true), run("/bin/zsh", &["-lic", line]));
        assert_eq!(
            cmd("/usr/bin/fish", false),
            run(
                "/usr/bin/fish",
                &["-l", "-c", "exec /bin/sh -c $argv[1]", line]
            )
        );
        assert_eq!(
            cmd("/usr/bin/fish", true),
            run(
                "/usr/bin/fish",
                &["-l", "-i", "-c", "exec /bin/sh -c $argv[1]", line]
            )
        );
        assert_eq!(
            cmd("/bin/tcsh", false),
            run("/bin/tcsh", &["-c", "exec /bin/sh -c $argv[1]:q", line])
        );
        assert_eq!(
            cmd("/usr/local/bin/pwsh-preview", true),
            run(
                "/usr/local/bin/pwsh-preview",
                &[
                    "-Login",
                    "-NoLogo",
                    "-Interactive",
                    "-CommandWithArgs",
                    "exec /bin/sh -c $args[0]",
                    line
                ]
            )
        );
        assert_eq!(cmd("/usr/bin/nu", false), run(SH, &["-lc", line]));
    }
}
