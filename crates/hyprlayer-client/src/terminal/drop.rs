//! Files dropped on a terminal paste their paths, quoted the way iTerm, Ghostty and Terminal.app do.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use hyprlayer_proto::WireError;
use hyprlayer_server::client::RpcClient;

/// Ghostty's escape set; Claude Code's image detection accepts every one of them.
const ESCAPED: &str = " \t\\'\"()[]{}<>`!#$&;|*?~";

/// One path as a shell word: backslash-escaped, or double-quoted when it is a Windows path.
pub fn quote(path: &str) -> String {
    match (windows(path), path.contains(' ')) {
        (true, true) => format!("\"{path}\""),
        (true, false) => path.to_string(),
        (false, _) => path
            .chars()
            .fold(String::with_capacity(path.len()), |mut s, c| {
                if ESCAPED.contains(c) {
                    s.push('\\');
                }
                s.push(c);
                s
            }),
    }
}

fn windows(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with(r"\\") || (b.len() > 2 && b[0].is_ascii_alphabetic() && &b[1..3] == b":\\")
}

/// The paste for paths that exist where the PTY runs.
pub fn paste_text<S: AsRef<str>>(paths: &[S]) -> String {
    paths
        .iter()
        .map(|p| quote(p.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A remote server can't read this machine's paths, so each file goes up as an attachment first.
pub async fn uploaded(
    client: &RpcClient,
    workstream: &str,
    paths: &[PathBuf],
) -> Result<String, WireError> {
    let mut stored = Vec::with_capacity(paths.len());
    for path in paths {
        stored.push(upload(client, workstream, path).await?);
    }
    Ok(paste_text(&stored))
}

async fn upload(client: &RpcClient, workstream: &str, path: &Path) -> Result<String, WireError> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|e| WireError::internal(format!("{name}: {e}")))?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    client
        .save_attachment(workstream.to_string(), name, data)
        .await
}
