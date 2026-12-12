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

/// fish reserves builtin names, so a profile can't redefine `exec`.
const FISH_EXEC: &str = "exec /bin/sh -c $argv[1]";

/// A pwsh profile can shadow `exec` and even `Microsoft.PowerShell.Core\Switch-Process` with a
/// function or alias, so the cmdlet comes from `GetCmdlet`. .NET starts with SIGPIPE ignored and
/// exec passes that on, which sh can't undo, so perl resets it first wherever there is a perl.
const PWSH_EXEC: &str = concat!(
    "$exec = $ExecutionContext.InvokeCommand.GetCmdlet('Microsoft.PowerShell.Core\\Switch-Process'); ",
    "$sh = '/bin/sh', '-c', $args[0]; ",
    "if ($ExecutionContext.InvokeCommand.GetCommand('perl', 'Application')) { ",
    "$sh = @('perl', '-e', '$SIG{PIPE} = \"DEFAULT\"; exec @ARGV or die \"$ARGV[0]: $!\\n\"', '--') + $sh }; ",
    "& $exec -WithCommand $sh",
);

/// csh and tcsh run under `-f`, reading their startup files in the shell's own order on one
/// line: csh expands aliases a line at a time, so an rc's `alias exec` can't reach the `exec`.
/// `"$argv[1]:q"` keeps an empty line a word. `-c` never sets `prompt` and an rc's `$<` would eat
/// commands fed on stdin, so the interactive run sets `prompt` itself, and reads the login files
/// too, as `bash -lic` does. A line skips `.login`, as `csh -c` always has.
const CSH_SYSTEM_RC: &str = "if (-r /etc/csh.cshrc) source /etc/csh.cshrc; ";
const CSH_SYSTEM_LOGIN: &str = "if (-r /etc/csh.login) source /etc/csh.login; ";
/// tcsh reads `.tcshrc` if there is one, else `.cshrc`; BSD csh only `.cshrc`.
const CSH_USER_RC: &str = "if ($?tcsh && -r ~/.tcshrc) source ~/.tcshrc; \
    if (! ($?tcsh && -r ~/.tcshrc) && -r ~/.cshrc) source ~/.cshrc; ";
const CSH_USER_LOGIN: &str = "if (-r ~/.login) source ~/.login; ";
const CSH_EXEC: &str = "exec /bin/sh -c \"$argv[1]:q\"";

fn csh_exec(interactive: bool) -> String {
    if interactive {
        [
            "set prompt = '%# '; ",
            CSH_SYSTEM_RC,
            CSH_SYSTEM_LOGIN,
            CSH_USER_RC,
            CSH_USER_LOGIN,
            CSH_EXEC,
        ]
        .concat()
    } else {
        [CSH_SYSTEM_RC, CSH_USER_RC, CSH_EXEC].concat()
    }
}

/// The arguments that make a non-sh `shell` read its login profile (and with `interactive`, its
/// interactive config), then exec sh on `line`. `None` for a shell whose way of passing an
/// argument to `-c` is unknown. pwsh takes `-Login` only first, and `-CommandWithArgs` from 7.4.
fn exec_sh_args(shell: &Path, line: &str, interactive: bool) -> Option<Vec<String>> {
    let args: Vec<String> = match family(shell) {
        "fish" => ["-l"]
            .into_iter()
            .chain(interactive.then_some("-i"))
            .chain(["-c", FISH_EXEC])
            .map(str::to_string)
            .collect(),
        "csh" | "tcsh" => vec!["-f".into(), "-c".into(), csh_exec(interactive)],
        "pwsh" => ["-Login", "-NoLogo"]
            .into_iter()
            .chain(interactive.then_some("-Interactive"))
            .chain(["-CommandWithArgs", PWSH_EXEC])
            .map(str::to_string)
            .collect(),
        _ => return None,
    };
    Some(args.into_iter().chain([line.to_string()]).collect())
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
            run(
                "/bin/tcsh",
                &[
                    "-f",
                    "-c",
                    &[CSH_SYSTEM_RC, CSH_USER_RC, CSH_EXEC].concat(),
                    line
                ]
            )
        );
        let interactive = cmd("/bin/csh", true).args;
        assert!(
            interactive[2].starts_with("set prompt = '%# '; ")
                && interactive[2].ends_with(CSH_EXEC)
                && interactive[2].contains("source ~/.login"),
            "{interactive:?}"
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
                    PWSH_EXEC,
                    line
                ]
            )
        );
        assert_eq!(cmd("/usr/bin/nu", false), run(SH, &["-lc", line]));
    }
}
