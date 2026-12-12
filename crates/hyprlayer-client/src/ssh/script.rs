//! sshd hands the command to the user's login shell, which may be fish, tcsh, nu or pwsh: none of
//! them reads sh, and even inside single quotes fish reads `\\` and `\'`, tcsh rejects a newline,
//! pwsh takes curly quotes for quotes, and nu and pwsh don't join `'a'\''b'` as sh does.

/// A sh script for a host, as the one command every login shell runs the same way: `exec /bin/sh`
/// on a single-quoted word of plain ASCII that has sh's `printf` spell the script out, then
/// `exec /bin/sh -c` on it. stdin passes through to the script, as an upload needs.
pub(crate) struct RemoteScript(String);

impl RemoteScript {
    pub(crate) fn sh(script: &str) -> Self {
        Self(format!(
            "exec /bin/sh -c 'exec /bin/sh -c \"$(printf \"{}\")\"'",
            printf_format(script)
        ))
    }

    /// What ssh sends as the remote command.
    pub(crate) fn command(&self) -> &str {
        &self.0
    }
}

/// Bytes every shell, printf and sh's double quotes leave alone. macOS's sh (bash 3.2) brace-expands
/// inside `"$(printf "…")"`, so punctuation stays out.
fn plain(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b" _-.,:/=+@".contains(&byte)
}

/// `script` as a `printf` format: every byte but [`plain`] ones becomes a three-digit octal escape.
fn printf_format(script: &str) -> String {
    script
        .bytes()
        .map(|byte| {
            if plain(byte) {
                char::from(byte).to_string()
            } else {
                format!("\\{byte:03o}")
            }
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Output, Stdio};

    use super::*;

    const LOGIN_SHELLS: &[&str] = &[
        "sh", "bash", "zsh", "dash", "ksh", "fish", "tcsh", "csh", "nu", "pwsh",
    ];

    /// Quotes, backslashes, `%`, `!`, a heredoc, curly quotes and an exit status: what the
    /// provisioning and swap scripts hold, and the characters each shell's quoting treats apart.
    const SCRIPT: &str = r#"set -e
x='it'\''s "dq" $HOME \\ \n %d !x ! `echo bt` é 日本 ‘curly’ “dq” {a,b} ~ * ;'
printf '%s\n' "$x"
printf 'a\tb\\n%%\n'
r="$HOME/none"; { if [ -f "$r/swap" ]; then echo y; else echo n; fi; }
printf '%s|' "$#" "$(cat)"
cat <<'EOF'
heredoc $x \\
EOF
exit 3"#;

    fn on_path(name: &str) -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    }

    /// `HYPRLAYER_TEST_LOGIN_SHELL`, the static fish #432's tests use, and the shells on PATH.
    fn login_shells() -> Vec<PathBuf> {
        let mut shells: Vec<PathBuf> = std::env::var_os("HYPRLAYER_TEST_LOGIN_SHELL")
            .map(|shells| std::env::split_paths(&shells).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .chain(
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".cache/pr432/shells/fish-dl/fish")),
            )
            .chain(LOGIN_SHELLS.iter().filter_map(|name| on_path(name)))
            .filter(|shell| {
                Command::new(shell)
                    .args(["-c", "exit 0"])
                    .stdin(Stdio::null())
                    .output()
                    .is_ok_and(|out| out.status.success())
            })
            .collect();
        shells.dedup();
        shells
    }

    /// As sshd runs a command: `<login shell> -c <command>`, here with a home of its own, an empty
    /// profile, and `stdin` piped in as an upload is.
    fn run(shell: &std::path::Path, command: &str, home: &std::path::Path) -> Output {
        let mut child = Command::new(shell)
            .args(["-c", command])
            .current_dir(home)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"uploaded\x00\xff bytes")
            .unwrap();
        child.wait_with_output().unwrap()
    }

    #[test]
    fn every_login_shell_runs_the_script_as_sh_does() {
        let home = tempfile::tempdir().unwrap();
        let want = run(std::path::Path::new("/bin/sh"), SCRIPT, home.path());
        assert_eq!(want.status.code(), Some(3), "{want:?}");
        let command = RemoteScript::sh(SCRIPT);
        let shells = login_shells();
        eprintln!("login shells: {shells:?}");
        let differs: Vec<String> = shells
            .iter()
            .map(|shell| (shell, run(shell, command.command(), home.path())))
            .filter(|(_, got)| {
                (got.status.code(), &got.stdout) != (want.status.code(), &want.stdout)
            })
            .map(|(shell, got)| {
                format!(
                    "{}: {:?} {:?} {:?}",
                    shell.display(),
                    got.status.code(),
                    String::from_utf8_lossy(&got.stdout),
                    String::from_utf8_lossy(&got.stderr)
                )
            })
            .collect();
        assert!(differs.is_empty(), "{differs:#?}");
    }

    /// The one word holds no quote, backslash pair, brace, newline or non-ASCII character, which
    /// fish, tcsh, nu, pwsh and bash 3.2 each read in their own way.
    #[test]
    fn the_command_is_one_single_quoted_word_of_plain_characters() {
        let command = RemoteScript::sh(SCRIPT);
        let word = command
            .command()
            .strip_prefix("exec /bin/sh -c '")
            .and_then(|rest| rest.strip_suffix('\''))
            .unwrap_or_else(|| panic!("{}", command.command()));
        assert!(
            word.bytes()
                .all(|b| (0x20..0x7f).contains(&b) && !b"'{}".contains(&b))
                && !word.contains(r"\\"),
            "{word}"
        );
    }

    #[test]
    fn an_empty_script_does_nothing() {
        let home = tempfile::tempdir().unwrap();
        for shell in login_shells() {
            let got = run(&shell, RemoteScript::sh("").command(), home.path());
            assert!(
                got.status.success() && got.stdout.is_empty(),
                "{}: {got:?}",
                shell.display()
            );
        }
    }
}
