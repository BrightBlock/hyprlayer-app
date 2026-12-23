use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hyprlayer_core::terminal::TerminalEvent;
use hyprlayer_server::client::TerminalStream;
use tokio::time::Instant;

/// Terminal input is base64 on the wire.
pub fn keystrokes(text: &str) -> String {
    STANDARD.encode(text)
}

// WHY: the echo of the typed line never holds the joined word, so a wait for it sees only the output.
// WHY: a shell terminal runs PowerShell on Windows, which has no `yes`.
pub const FLOOD: &str = match cfg!(windows) {
    true => {
        "$l = '0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz'; while ($true) { [Console]::Out.WriteLine($l) }"
    }
    false => "yes 0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz",
};

pub fn shell_print(head: &str, tail: &str) -> String {
    match cfg!(windows) {
        true => format!("Write-Output ('{head}' + '{tail}')\r"),
        false => format!("printf '{head}%s\\n' {tail}\n"),
    }
}

pub fn shell_print_size(head: &str, tail: &str) -> String {
    let done = shell_print(head, tail);
    match cfg!(windows) {
        true => format!(
            "'SIZE={{0}}x{{1}}' -f $Host.UI.RawUI.WindowSize.Height, $Host.UI.RawUI.WindowSize.Width; {done}"
        ),
        false => format!("printf 'SIZE=%s\\n' \"$(stty size | tr ' ' x)\"; {done}"),
    }
}

/// Decoded output, without escape sequences, until `needle` appears, the
/// terminal exits, or `within` passes. The caller asserts on what came back.
pub async fn read_until(events: &mut TerminalStream, needle: &str, within: Duration) -> String {
    let deadline = Instant::now() + within;
    let mut text = String::new();
    while !text.contains(needle) {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(TerminalEvent::Output { data, .. })) => {
                text.push_str(&String::from_utf8_lossy(
                    &STANDARD.decode(data).unwrap_or_default(),
                ));
            }
            Ok(Some(TerminalEvent::Resized { .. } | TerminalEvent::Clipboard { .. })) => {}
            Ok(Some(TerminalEvent::Exited { .. })) | Ok(None) | Err(_) => break,
        }
    }
    plain(&text)
}

/// The next output's base64, past any size change; `None` once the terminal exits or the stream ends.
pub async fn next_output(events: &mut TerminalStream) -> Option<String> {
    loop {
        match events.recv().await? {
            TerminalEvent::Output { data, .. } => return Some(data),
            TerminalEvent::Resized { .. } | TerminalEvent::Clipboard { .. } => {}
            TerminalEvent::Exited { .. } => return None,
        }
    }
}

/// Drops CSI and OSC sequences: bash's bracketed-paste toggle would otherwise
/// prefix the first line of a command's output.
fn plain(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The exit code once the terminal reports `Exited`; `None` if it never does.
pub async fn wait_for_exit(events: &mut TerminalStream, within: Duration) -> Option<Option<i32>> {
    let deadline = Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(TerminalEvent::Exited { code })) => return Some(code),
            Ok(Some(
                TerminalEvent::Output { .. }
                | TerminalEvent::Resized { .. }
                | TerminalEvent::Clipboard { .. },
            )) => {}
            Ok(None) | Err(_) => return None,
        }
    }
}
