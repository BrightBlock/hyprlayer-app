use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use crate::contract::launch::OneShot;
use crate::error::Result;
use crate::process::Exec;

pub const TITLE_SYSTEM: &str = "You name coding requests with short titles.";

// WHY: outside any repo so the project's context can't leak in; no tools, MCP servers or default system prompt, they cost ~7x the tokens.
pub async fn run(
    bin: &Path,
    path: &OsStr,
    auth_env: &[(String, String)],
    flag: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<OneShot> {
    let mut exec = Exec::new(bin)
        .arg("-p")
        .args([
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
        ])
        .args(["--system-prompt", system])
        .cwd(std::env::temp_dir())
        .stdin(prompt.as_bytes().to_vec());
    if !flag.is_empty() {
        exec = exec.arg("--model").arg(flag);
    }
    exec = exec
        .arg("--output-format")
        .arg("json")
        .env("PATH", path)
        .timeout(timeout);
    for (k, v) in auth_env {
        exec = exec.env(k, v);
    }

    let out = exec.run().await?;
    let stdout = out.stdout.trim();
    match serde_json::from_str::<serde_json::Value>(stdout) {
        Ok(v) => Ok(OneShot {
            text: v
                .get("result")
                .and_then(|r| r.as_str())
                .unwrap_or_default()
                .to_string(),
            cost_usd: v.get("total_cost_usd").and_then(|c| c.as_f64()),
        }),
        // WHY: JSON that isn't one object is a stream or an error, never a reply.
        Err(_) if stdout.starts_with('{') => Ok(OneShot::default()),
        Err(_) => Ok(OneShot {
            text: out.stdout,
            cost_usd: None,
        }),
    }
}
