//! The updater's network half shells out to `curl`, as provisioning does (ADR-0008's updater
//! amendment). http is allowed only to this machine, for a test server.

use std::path::Path;
use std::process::Stdio;

use url::Url;

use super::manifest::is_loopback;

const CONNECT_TIMEOUT: &str = "20";
const MANIFEST_TIMEOUT: &str = "60";
const DOWNLOAD_TIMEOUT: &str = "1200";

fn curl(url: &Url, max_time: &str) -> tokio::process::Command {
    let proto = if url.scheme() == "http" && is_loopback(url) {
        "=http"
    } else {
        "=https"
    };
    let mut cmd = tokio::process::Command::new("curl");
    crate::supervisor::hide_console(&mut cmd);
    cmd.arg("-sSL")
        .args(["--proto", proto, "--proto-redir", "=https"])
        .args(["--connect-timeout", CONNECT_TIMEOUT, "--max-time", max_time])
        .arg(url.as_str())
        .kill_on_drop(true)
        .stdin(Stdio::null());
    cmd
}

async fn run(mut cmd: tokio::process::Command) -> Result<Vec<u8>, String> {
    let output = cmd
        .output()
        .await
        .map_err(|e| format!("could not run curl: {e}"))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(match stderr.trim() {
        "" => format!("curl exited {}", output.status),
        stderr => stderr.to_string(),
    })
}

/// `None` for a 404: a channel nothing was published to yet has no update, not a failed check.
pub async fn manifest(url: &Url) -> Result<Option<Vec<u8>>, String> {
    let mut cmd = curl(url, MANIFEST_TIMEOUT);
    cmd.args(["-w", "\\n%{http_code}"]);
    let out = run(cmd).await?;
    let split = out
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or("curl wrote no status")?;
    match String::from_utf8_lossy(&out[split + 1..]).trim() {
        "200" => Ok(Some(out[..split].to_vec())),
        "404" => Ok(None),
        code => Err(format!("HTTP {code}")),
    }
}

pub async fn download(url: &Url, dest: &Path) -> Result<(), String> {
    let mut cmd = curl(url, DOWNLOAD_TIMEOUT);
    cmd.arg("-f").arg("-o").arg(dest);
    run(cmd).await.map(drop)
}
