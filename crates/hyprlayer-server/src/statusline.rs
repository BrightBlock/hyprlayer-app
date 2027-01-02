use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use hyprlayer_core::agent::{self, StatuslineHooks};
use hyprlayer_models::{AgentStatusReport, Harness};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::client::RpcClient;

/// The TUI aborts a statusLine run when the next one starts; the report must not hold up the user's.
const REPORT_BUDGET: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatuslineEngine(pub Harness);

impl StatuslineEngine {
    pub fn parse(s: &str) -> Option<Self> {
        Harness::ALL
            .into_iter()
            .find(|h| h.as_str() == s && agent::hook_support(*h).statusline.is_some())
            .map(Self)
    }
}

/// Always exits 0: a failing statusLine would blank the user's own (and after 30 failures agy disables it).
pub async fn run_statusline(engine: StatuslineEngine) -> i32 {
    let Some(hooks) = agent::hook_support(engine.0).statusline else {
        return 0;
    };
    let Some(raw) = crate::hook::read_stdin() else {
        return 0;
    };
    let payload: Option<Value> = serde_json::from_slice(&raw).ok();
    let report = async {
        let parsed = payload.as_ref().and_then(|p| (hooks.parse_report)(p));
        if let Some(report) = parsed {
            let _ = tokio::time::timeout(REPORT_BUDGET, send(report)).await;
        }
    };
    let (_, printed) = tokio::join!(report, user_status_line(hooks, payload.as_ref(), &raw));
    if let Some(printed) = printed {
        let _ = std::io::stdout().write_all(&printed);
    }
    0
}

async fn send(report: AgentStatusReport) {
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let (Some(token), Some(socket)) = (env("HYPRLAYER_AGENT_TOKEN"), env("HYPRLAYER_SOCKET"))
    else {
        return;
    };
    let Ok(client) = RpcClient::connect_socket(&PathBuf::from(socket)).await else {
        return;
    };
    drop(client.take_events());
    let _ = client.report_agent_status(token, report).await;
}

async fn user_status_line(
    hooks: StatuslineHooks,
    payload: Option<&Value>,
    stdin: &[u8],
) -> Option<Vec<u8>> {
    let command = (hooks.user_command)(payload)?;
    #[cfg(not(windows))]
    let mut cmd = {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg(&command);
        cmd
    };
    // Both CLIs run statusLine commands through `cmd /C` on Windows.
    #[cfg(windows)]
    let mut cmd = {
        let mut cmd = tokio::process::Command::new("cmd");
        cmd.arg("/C").raw_arg(&command);
        cmd
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(stdin).await;
    }
    Some(child.wait_with_output().await.ok()?.stdout)
}
