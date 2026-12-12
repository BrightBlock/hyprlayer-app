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
