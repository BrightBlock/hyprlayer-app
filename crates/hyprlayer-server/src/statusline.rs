//! `hyprlayer-server statusline <claude|antigravity>`: a hooked PTY's statusLine, which reports
//! model, effort, context (and for Antigravity, conversation id and mode), then runs the user's
//! own statusLine with the same input and prints what it prints.

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use hyprlayer_models::{AgentStatusReport, PtyAgentContext};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::client::RpcClient;

/// The TUI aborts a statusLine run when the next one starts; the report must not hold up the user's.
const REPORT_BUDGET: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatuslineEngine {
    Claude,
    Antigravity,
}

impl StatuslineEngine {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(Self::Claude),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }
}

/// Always exits 0: a failing statusLine would blank the user's own (and after 30 failures agy disables it).
pub async fn run_statusline(engine: StatuslineEngine) -> i32 {
    let Some(raw) = crate::hook::read_stdin() else {
        return 0;
    };
    let payload: Option<Value> = serde_json::from_slice(&raw).ok();
    let report = async {
        let parsed = payload.as_ref().and_then(|p| match engine {
            StatuslineEngine::Claude => report_of_claude(p),
            StatuslineEngine::Antigravity => report_of_antigravity(p),
        });
        if let Some(report) = parsed {
            let _ = tokio::time::timeout(REPORT_BUDGET, send(report)).await;
        }
    };
    let (_, printed) = tokio::join!(report, user_status_line(engine, payload.as_ref(), &raw));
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

/// Exactly the fields claude filled; a null `used_percentage` (no usage yet, or after `/clear`) is no context.
fn report_of_claude(payload: &Value) -> Option<AgentStatusReport> {
    payload.as_object()?;
    let text = |pointer: &str| payload.pointer(pointer)?.as_str().map(str::to_string);
    let context = payload.get("context_window").and_then(|w| {
        Some(PtyAgentContext {
            tokens: u32::try_from(w.get("total_input_tokens")?.as_u64()?).ok()?,
            window: u32::try_from(w.get("context_window_size")?.as_u64()?).ok()?,
            percent: Some(w.get("used_percentage")?.as_f64()?.round() as u32),
        })
    });
    Some(AgentStatusReport {
        model: text("/model/id"),
        effort: text("/effort/level"),
        context,
        session_id: None,
        permission_mode: None,
    })
}

/// Fields Antigravity pipes to its statusLine: model/effort, context, conversation_id and cycle_mode.
fn report_of_antigravity(payload: &Value) -> Option<AgentStatusReport> {
    payload.as_object()?;
    let text = |pointer: &str| {
        payload
            .pointer(pointer)?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let context = payload.get("context_window").and_then(|w| {
        // Before the first model response `current_usage` is null and `context_window_size` may be 0.
        if w.get("current_usage").is_none_or(Value::is_null) {
            return None;
        }
        let window = u32::try_from(w.get("context_window_size")?.as_u64()?).ok()?;
        if window == 0 {
            return None;
        }
        Some(PtyAgentContext {
            tokens: u32::try_from(w.get("total_input_tokens")?.as_u64()?).ok()?,
            window,
            percent: Some(w.get("used_percentage")?.as_f64()?.round() as u32),
        })
    });
    let authenticating = payload
        .get("agent_state")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "authenticating" || s == "initializing");
    let permission_mode = if authenticating {
        None
    } else {
        Some(
            match payload.get("cycle_mode").and_then(Value::as_str) {
                Some("accept-edits") => "acceptEdits",
                Some("auto") => "auto",
                Some("plan") => "plan",
                _ => "default",
            }
            .to_string(),
        )
    };
    Some(AgentStatusReport {
        model: text("/model/id").or_else(|| text("/model/display_name")),
        effort: text("/model/effort"),
        context,
        session_id: text("/conversation_id").or_else(|| text("/session_id")),
        permission_mode,
    })
}

/// The user's statusLine output, or `None` when they have none or it can't run.
async fn user_status_line(
    engine: StatuslineEngine,
    payload: Option<&Value>,
    stdin: &[u8],
) -> Option<Vec<u8>> {
    let command = match engine {
        StatuslineEngine::Claude => user_command_claude(payload)?,
        StatuslineEngine::Antigravity => user_command_antigravity()?,
    };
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

/// claude's precedence: the project's local then shared settings, then the user's; the first `statusLine` wins.
fn user_command_claude(payload: Option<&Value>) -> Option<String> {
    let project = payload
        .and_then(|p| {
            p.pointer("/workspace/project_dir")
                .or_else(|| p.pointer("/workspace/current_dir"))
                .or_else(|| p.get("cwd"))
        })
        .and_then(Value::as_str)
        .map(|dir| PathBuf::from(dir).join(".claude"));
    let user = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")));
    let files = project
        .iter()
        .flat_map(|dir| [dir.join("settings.local.json"), dir.join("settings.json")])
        .chain(user.map(|dir| dir.join("settings.json")));
    for file in files {
        let Some(settings) = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        let Some(line) = settings.get("statusLine") else {
            continue;
        };
        if line.get("type")?.as_str()? != "command" {
            return None;
        }
        return line.get("command")?.as_str().map(str::to_string);
    }
    None
}

/// Antigravity's own `~/.gemini/antigravity-cli/settings.json` `statusLine.command`, when enabled.
fn user_command_antigravity() -> Option<String> {
    let home = dirs::home_dir()?;
    let file = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json");
    let settings: Value = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
    let line = settings.get("statusLine")?.as_object()?;
    if line.get("enabled").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    if line
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t != "command")
    {
        return None;
    }
    let command = line
        .get("command")?
        .as_str()
        .filter(|c| !c.trim().is_empty())?;
    Some(match command.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home.display()),
        None => command.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_statusline_parses_model_effort_context_mode_and_conversation_id() {
        let auth = serde_json::json!({
            "conversation_id": "",
            "model": null,
            "agent_state": "authenticating",
            "context_window": {
                "total_input_tokens": 0,
                "context_window_size": 0,
                "used_percentage": 0,
                "current_usage": null
            }
        });
        let report = report_of_antigravity(&auth).unwrap();
        assert_eq!(report.model, None);
        assert_eq!(report.effort, None);
        assert_eq!(report.context, None);
        assert_eq!(report.session_id, None);
        assert_eq!(report.permission_mode, None);

        let live = serde_json::json!({
            "conversation_id": "conv-99",
            "model": {
                "id": "Gemini 4 Neon (High)",
                "display_name": "Gemini 4 Neon (High)",
                "effort": "high"
            },
            "agent_state": "idle",
            "cycle_mode": "accept-edits",
            "context_window": {
                "total_input_tokens": 88244,
                "context_window_size": 1048576,
                "used_percentage": 14.6,
                "current_usage": { "input_tokens": 63382 }
            }
        });
        let report = report_of_antigravity(&live).unwrap();
        assert_eq!(report.model.as_deref(), Some("Gemini 4 Neon (High)"));
        assert_eq!(report.effort.as_deref(), Some("high"));
        assert_eq!(report.session_id.as_deref(), Some("conv-99"));
        assert_eq!(report.permission_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(
            report.context,
            Some(PtyAgentContext {
                tokens: 88244,
                window: 1048576,
                percent: Some(15),
            })
        );
    }
}
