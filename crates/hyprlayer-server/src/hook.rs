//! `hyprlayer-server hook <engine> [Event]`: a claude, codex, antigravity or opencode hook that reports one signal and gets out of the way.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::lead::LEAD_SCRATCH_ENV;
use hyprlayer_core::runtime::agent_control::truncate_last_reply;
use hyprlayer_models::{
    AgentSignal, AgentTask, ClaudeWorktreeAnswer, ClaudeWorktreeEvent, LeadWriteScope, PlanStep,
    TOOL_TARGET_CHARS,
};
use serde_json::Value;

use crate::client::RpcClient;
use crate::shell::{self, is_name, Command, Item, Part, Script, Simple, Word, KEYWORDS};

/// A slow or hung server must never stall the agent's turn.
const REPORT_BUDGET: Duration = Duration::from_millis(500);
/// Leaves 30 s of claude's 120 s `WorktreeCreate` timeout for the local fallback.
const CREATE_BUDGET: Duration = Duration::from_secs(90);
const PROMPT_BYTES: usize = 2 * 1024;
/// The server keeps a reply whole for `wait_agent` and cuts its own copy for lists and desktops.
const HOOK_REPLY_BYTES: usize = 1024 * 1024;
/// A longer plan is no checklist: the hook leaves the agent's last plan as it was.
const MAX_PLAN_STEPS: usize = 100;
const PLAN_STEP_CHARS: usize = 200;
/// claude's answer that skips its "Switch model?" dialog.
const ALLOW_SWITCH: &str =
    r#"{"hookSpecificOutput":{"hookEventName":"PreModelSwitch","permissionDecision":"allow"}}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEngine {
    Claude,
    Codex,
    Antigravity,
    /// hyprlayer's plugin in opencode's server, one event per run; see `opencode_plugin.js`.
    Opencode,
}

impl HookEngine {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(HookEngine::Claude),
            "codex" => Some(HookEngine::Codex),
            "antigravity" => Some(HookEngine::Antigravity),
            "opencode" => Some(HookEngine::Opencode),
            _ => None,
        }
    }
}

/// Never logs, and exits 0 unless `WorktreeCreate` can make no worktree at all: a failing hook
/// would surface in the agent's TUI.
pub async fn run_hook(engine: HookEngine, event: Option<String>) -> i32 {
    // codex and antigravity parse stdout as JSON after exit 0; a closed stdout must not panic.
    let ack = || {
        if matches!(engine, HookEngine::Codex | HookEngine::Antigravity) {
            let _ = writeln!(std::io::stdout(), "{{}}");
        }
    };
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let (socket, token) = (env("HYPRLAYER_SOCKET"), env("HYPRLAYER_AGENT_TOKEN"));
    match (engine, event.as_deref()) {
        // claude takes the last stdout line as the worktree, so even a tokenless hook must answer.
        (HookEngine::Claude, Some("WorktreeCreate")) => {
            return create_worktree(socket, token).await
        }
        (HookEngine::Claude, Some(done @ ("WorktreeRemove" | "SubagentStop"))) => {
            return worktree_done(done, socket, token).await;
        }
        _ => {}
    }
    let (Some(token), Some(socket)) = (token, socket) else {
        ack();
        return 0;
    };
    if engine == HookEngine::Claude && event.as_deref() == Some("PreModelSwitch") {
        let _ = read_stdin();
        return allow_driven_switch(PathBuf::from(socket), token).await;
    }
    let Some(signal) = read_stdin().and_then(|raw| trim(&raw, engine, event)) else {
        ack();
        return 0;
    };
    let _ = tokio::time::timeout(REPORT_BUDGET, report(PathBuf::from(socket), token, signal)).await;
    ack();
    0
}

async fn report(socket: PathBuf, token: String, signal: AgentSignal) {
    let Ok(client) = RpcClient::connect_socket(&socket).await else {
        return;
    };
    drop(client.take_events());
    let _ = client.report_agent_signal(token, signal).await;
}

/// Allows only a switch the status bar is driving; silence leaves the user's own switches to claude.
async fn allow_driven_switch(socket: PathBuf, token: String) -> i32 {
    let ask = async {
        let client = RpcClient::connect_socket(&socket).await.ok()?;
        drop(client.take_events());
        client.model_switch_pending(token).await.ok()
    };
    if let Ok(Some(true)) = tokio::time::timeout(REPORT_BUDGET, ask).await {
        let _ = writeln!(std::io::stdout(), "{ALLOW_SWITCH}");
    }
    0
}

async fn create_worktree(socket: Option<String>, token: Option<String>) -> i32 {
    let payload: Option<Value> = read_stdin().and_then(|raw| serde_json::from_slice(&raw).ok());
    let text = |key: &str| payload.as_ref()?.get(key)?.as_str().map(str::to_string);
    let (Some(name), Some(cwd)) = (text("name"), text("cwd")) else {
        eprintln!("hyprlayer: the WorktreeCreate payload has no name or cwd");
        return 1;
    };
    let event = ClaudeWorktreeEvent::Create {
        name: name.clone(),
        cwd: cwd.clone(),
        session_id: text("session_id"),
    };
    let ask = ask_worktree(socket, token, event);
    let path = match tokio::time::timeout(CREATE_BUDGET, ask).await {
        Ok(Some(ClaudeWorktreeAnswer::Path(path))) => path,
        _ => match fallback_worktree(
            Path::new(&cwd),
            &name,
            std::env::var_os(LEAD_SCRATCH_ENV).is_some(),
        ) {
            Ok(path) => path,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        },
    };
    let _ = writeln!(std::io::stdout(), "{path}");
    0
}

async fn worktree_done(event: &str, socket: Option<String>, token: Option<String>) -> i32 {
    let payload: Option<Value> = read_stdin().and_then(|raw| serde_json::from_slice(&raw).ok());
    let text = |key: &str| payload.as_ref()?.get(key)?.as_str().map(str::to_string);
    let (event, removed) = match (event, text("worktree_path"), text("agent_id")) {
        ("WorktreeRemove", Some(worktree_path), _) => (
            ClaudeWorktreeEvent::Remove {
                worktree_path: worktree_path.clone(),
            },
            Some(worktree_path),
        ),
        ("SubagentStop", _, Some(agent_id)) => {
            (ClaudeWorktreeEvent::SubagentStop { agent_id }, None)
        }
        _ => return 0,
    };
    let ask = ask_worktree(socket, token, event);
    let answer = tokio::time::timeout(REPORT_BUDGET, ask)
        .await
        .ok()
        .flatten();
    if let Some(path) = removed.filter(|_| !matches!(answer, Some(ClaudeWorktreeAnswer::Path(_)))) {
        remove_claude_layout(Path::new(&path));
    }
    0
}

async fn ask_worktree(
    socket: Option<String>,
    token: Option<String>,
    event: ClaudeWorktreeEvent,
) -> Option<ClaudeWorktreeAnswer> {
    let client = RpcClient::connect_socket(Path::new(&socket?)).await.ok()?;
    drop(client.take_events());
    client.claude_worktree(token?, event).await.ok()
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()),
        false => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

/// With a create hook installed claude removes neither the worktree nor its branch; `-d` keeps an
/// unmerged branch.
fn remove_claude_layout(path: &Path) {
    let layout = path.parent().filter(|p| p.ends_with(".claude/worktrees"));
    let (Some(top), Some(name)) = (layout.and_then(|p| p.parent()?.parent()), path.file_name())
    else {
        return;
    };
    let path = path.to_string_lossy();
    let _ = git(top, &["worktree", "remove", "--force", &path]);
    let _ = git(
        top,
        &[
            "branch",
            "-d",
            &format!("worktree-{}", name.to_string_lossy()),
        ],
    );
}

/// What claude gets when the server made no worktree. A Lead's is checked out only by the
/// server, which runs none of the project's hooks; `claude_layout_worktree` would run them on
/// files the Lead chose.
fn fallback_worktree(cwd: &Path, name: &str, lead: bool) -> Result<String, String> {
    match lead {
        true => Err(
            "hyprlayer: the server did not create the Lead's worktree, and a Lead's \
                     worktree is never made without it; try again once the server answers"
                .into(),
        ),
        false => claude_layout_worktree(cwd, name),
    }
}

/// The worktree claude makes with no hook installed: `worktree-<name>` off the origin default.
fn claude_layout_worktree(cwd: &Path, name: &str) -> Result<String, String> {
    let top = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?);
    let path = top.join(".claude").join("worktrees").join(name);
    let path_str = path.to_string_lossy().into_owned();
    if path.is_dir() {
        return Ok(path_str);
    }
    let branch = format!("worktree-{name}");
    let base =
        git(&top, &["rev-parse", "--abbrev-ref", "origin/HEAD"]).unwrap_or_else(|_| "HEAD".into());
    let local = format!("refs/heads/{branch}");
    let add: Vec<&str> = match git(&top, &["rev-parse", "--verify", "--quiet", &local]) {
        Ok(_) => vec!["worktree", "add", &path_str, &branch],
        Err(_) => vec!["worktree", "add", "-b", &branch, &path_str, &base],
    };
    git(&top, &add)?;
    Ok(path_str)
}

pub(crate) fn read_stdin() -> Option<Vec<u8>> {
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw).ok()?;
    Some(raw)
}

/// The fields the fold reads, cut to size; `None` for a payload that isn't a JSON object.
fn trim(raw: &[u8], engine: HookEngine, event: Option<String>) -> Option<AgentSignal> {
    match engine {
        HookEngine::Antigravity => return trim_antigravity(raw, event),
        HookEngine::Opencode => return trim_opencode(raw),
        HookEngine::Claude | HookEngine::Codex => {}
    }
    let payload: Value = serde_json::from_slice(raw).ok()?;
    let payload = payload.as_object()?;
    let text = |key: &str| payload.get(key)?.as_str().map(str::to_string);
    let event = event.or_else(|| text("hook_event_name"))?;
    // `StopFailure`'s kind (`authentication_failed`), else the first line of its details.
    let failure = || {
        text("error")
            .or_else(|| text("error_details"))
            .and_then(|e| {
                e.lines()
                    .next()
                    .map(|l| l.trim().chars().take(TOOL_TARGET_CHARS).collect())
            })
    };
    let tool_target = payload.get("tool_input").and_then(|input| {
        ["command", "file_path", "pattern", "url"]
            .iter()
            .find_map(|key| input.get(key)?.as_str())
            .map(|target| target.chars().take(TOOL_TARGET_CHARS).collect())
    });
    let tool_name = text("tool_name");
    let (task_started, task_stopped) = if engine == HookEngine::Claude && event == "PostToolUse" {
        claude_post_tool_tasks(tool_name.as_deref(), payload)
    } else {
        (None, None)
    };
    let plan = (engine == HookEngine::Codex && event == "PostToolUse")
        .then(|| codex_plan(tool_name.as_deref(), payload))
        .flatten();
    Some(AgentSignal {
        event,
        session_id: text("session_id"),
        source: text("source"),
        reason: text("reason").or_else(failure),
        tool_name,
        tool_target,
        notification_type: text("notification_type"),
        last_assistant_message: text("last_assistant_message")
            .map(|m| truncate_last_reply(&m, HOOK_REPLY_BYTES)),
        turn_id: text("turn_id"),
        prompt: text("prompt").map(|p| truncate(p, PROMPT_BYTES)),
        permission_mode: text("permission_mode"),
        effort: payload
            .get("effort")
            .and_then(|e| e.get("level")?.as_str())
            .map(str::to_string),
        model: text("model"),
        to_model: text("to_model"),
        // Codex's rollout carries settings; Claude's transcript carries background-task completions.
        transcript_path: text("transcript_path")
            .filter(|_| matches!(engine, HookEngine::Codex | HookEngine::Claude)),
        written_paths: written_paths(payload),
        task_started,
        task_stopped,
        pending_tasks: None,
        plan,
    })
}

/// An `update_plan` call's steps; `None` for any other tool or a plan that isn't a list of steps.
fn codex_plan(
    tool_name: Option<&str>,
    payload: &serde_json::Map<String, Value>,
) -> Option<Vec<PlanStep>> {
    (tool_name == Some("update_plan")).then_some(())?;
    let steps = payload.get("tool_input")?.get("plan")?.as_array()?;
    (steps.len() <= MAX_PLAN_STEPS).then_some(())?;
    let text = |step: &Value, key: &str| -> Option<String> {
        Some(
            step.get(key)?
                .as_str()?
                .chars()
                .take(PLAN_STEP_CHARS)
                .collect(),
        )
    };
    steps
        .iter()
        .map(|step| {
            Some(PlanStep {
                step: text(step, "step")?,
                status: text(step, "status")?,
            })
        })
        .collect()
}

fn trim_antigravity(raw: &[u8], event: Option<String>) -> Option<AgentSignal> {
    let payload: Value = serde_json::from_slice(raw).ok()?;
    let payload = payload.as_object()?;
    let text = |key: &str| {
        payload
            .get(key)?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let hook_event = event.or_else(|| text("hookEventName"))?;
    let session_id = text("conversationId");
    let model = text("modelName");
    let cwd = text("cwd");

    match hook_event.as_str() {
        "SessionStart" => Some(AgentSignal {
            event: "SessionStart".into(),
            session_id,
            model,
            ..Default::default()
        }),
        "PreInvocation" => {
            // Fires before every model call in a turn; only the first starts the turn.
            if payload
                .get("invocationNum")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 0)
            {
                return None;
            }
            Some(AgentSignal {
                event: "UserPromptSubmit".into(),
                session_id,
                model,
                prompt: text("lastUserInput").map(|p| truncate(p, PROMPT_BYTES)),
                ..Default::default()
            })
        }
        "PreToolUse" | "PostToolUse" => {
            let call = payload.get("toolCall");
            let raw_name = call.and_then(|c| c.get("name")?.as_str());
            let tool_name = raw_name.map(|name| match name {
                "ask_question" => "AskUserQuestion".to_string(),
                other => other.to_string(),
            });
            let args = call.and_then(|c| c.get("args"));
            let tool_target = args.and_then(|input| {
                [
                    "CommandLine",
                    "command",
                    "Path",
                    "TargetFile",
                    "file_path",
                    "Query",
                    "query",
                    "Url",
                    "url",
                    "pattern",
                ]
                .iter()
                .find_map(|key| input.get(key)?.as_str())
                .map(|target| target.chars().take(TOOL_TARGET_CHARS).collect())
            });
            let written_paths = antigravity_written_paths(raw_name, args, cwd.as_deref());
            Some(AgentSignal {
                event: hook_event,
                session_id,
                model,
                tool_name,
                tool_target,
                written_paths,
                ..Default::default()
            })
        }
        "Stop" => {
            let reason_kind = text("terminationReason");
            let (mapped_event, reason, last_assistant_message, pending_tasks) =
                match reason_kind.as_deref() {
                    Some("USER_CANCELED") => ("Interrupt".into(), None, None, None),
                    Some("ERROR") => {
                        let err = text("error").and_then(|e| {
                            e.lines()
                                .next()
                                .map(|l| l.trim().chars().take(TOOL_TARGET_CHARS).collect())
                        });
                        ("StopFailure".into(), err, None, None)
                    }
                    _ => {
                        let (reply, tasks) = antigravity_stop_state(
                            text("transcriptPath").as_deref(),
                            session_id.as_deref(),
                        )
                        .map(|(reply, tasks)| {
                            (
                                reply.map(|m| truncate_last_reply(&m, HOOK_REPLY_BYTES)),
                                Some(tasks),
                            )
                        })
                        .unwrap_or((None, None));
                        ("Stop".into(), None, reply, tasks)
                    }
                };
            Some(AgentSignal {
                event: mapped_event,
                session_id,
                model,
                reason,
                last_assistant_message,
                pending_tasks,
                ..Default::default()
            })
        }
        _ => None,
    }
}

/// One event the opencode plugin forwarded, as the hook signal claude would send for it. A
/// subagent's run says nothing of the TUI's, and a tool or an ask outside the TUI's run (a
/// background subagent's, or a reply after an Esc) would leave a resting agent working.
fn trim_opencode(raw: &[u8]) -> Option<AgentSignal> {
    let report: Value = serde_json::from_slice(raw).ok()?;
    let kind = report.get("type")?.as_str()?;
    let data = report.get("data").unwrap_or(&Value::Null);
    let flag = |key: &str| report.get(key).and_then(Value::as_bool).unwrap_or(false);
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let subagent = flag("subagent");
    let outside_run = !flag("busy");
    let session_id = text(data, "sessionID").filter(|_| !subagent);
    let signal = |event: &str| AgentSignal {
        event: event.into(),
        session_id: session_id.clone(),
        ..Default::default()
    };
    match kind {
        "hyprlayer.ready" => Some(AgentSignal {
            event: "SessionStart".into(),
            ..Default::default()
        }),
        _ if subagent && !kind.starts_with("permission.") && !kind.starts_with("form.") => None,
        "session.created" => Some(signal("SessionStart")),
        "session.execution.started" => Some(AgentSignal {
            prompt: text(&report, "prompt").map(|p| truncate(p, PROMPT_BYTES)),
            ..signal("UserPromptSubmit")
        }),
        "session.execution.succeeded" => Some(AgentSignal {
            last_assistant_message: text(&report, "reply")
                .map(|m| truncate_last_reply(&m, HOOK_REPLY_BYTES)),
            ..signal("Stop")
        }),
        "session.execution.failed" => Some(AgentSignal {
            reason: data
                .pointer("/error/message")
                .and_then(Value::as_str)
                .and_then(|e| e.lines().next())
                .map(|l| l.trim().chars().take(TOOL_TARGET_CHARS).collect()),
            ..signal("StopFailure")
        }),
        "session.execution.interrupted" => Some(signal("Interrupt")),
        _ if outside_run => None,
        "session.tool.called" | "session.tool.success" | "session.tool.failed" => {
            let (name, input) = opencode_tool(&report, data)?;
            let called = kind == "session.tool.called";
            let cwd = text(&report, "cwd");
            Some(AgentSignal {
                tool_target: opencode_tool_target(&input),
                plan: called.then(|| opencode_plan(&name, &input)).flatten(),
                written_paths: match called {
                    true => Vec::new(),
                    false => opencode_written_paths(&name, &input, cwd.as_deref()),
                },
                tool_name: Some(name),
                ..signal(if called { "PreToolUse" } else { "PostToolUse" })
            })
        }
        // An ask's reply carries the ask, so it names the ask the way its request did.
        "permission.asked" | "permission.replied" => {
            let ask = match kind {
                "permission.asked" => data,
                _ => report.get("ask")?,
            };
            let (name, target) = opencode_permission(ask);
            Some(AgentSignal {
                tool_name: Some(name),
                tool_target: target,
                ..signal(match kind {
                    "permission.asked" => "PermissionRequest",
                    _ => "PostToolUse",
                })
            })
        }
        "form.created" | "form.replied" | "form.cancelled" => {
            if kind != "form.created" {
                report.get("ask")?;
            }
            Some(AgentSignal {
                tool_name: Some("AskUserQuestion".into()),
                ..signal(match kind {
                    "form.created" => "PreToolUse",
                    _ => "PostToolUse",
                })
            })
        }
        _ => None,
    }
}

/// A tool event's name, in claude's words, and the input its call carried.
fn opencode_tool(report: &Value, data: &Value) -> Option<(String, Value)> {
    let name = report.get("name")?.as_str().filter(|n| !n.is_empty())?;
    let input = data
        .get("input")
        .or_else(|| report.get("input"))
        .cloned()
        .unwrap_or(Value::Null);
    Some(hyprlayer_core::opencode::normalize_tool(name, input))
}

fn opencode_tool_target(input: &Value) -> Option<String> {
    ["command", "file_path", "pattern", "url"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .map(|target| target.chars().take(TOOL_TARGET_CHARS).collect())
}

/// A `todowrite`'s list, as the plan a codex `update_plan` sets; it replaces the last one.
fn opencode_plan(name: &str, input: &Value) -> Option<Vec<PlanStep>> {
    (name == "TodoWrite").then_some(())?;
    let todos = input.get("todos")?.as_array()?;
    (todos.len() <= MAX_PLAN_STEPS).then_some(())?;
    todos
        .iter()
        .map(|todo| {
            let text = |key: &str| -> Option<String> {
                Some(
                    todo.get(key)?
                        .as_str()?
                        .chars()
                        .take(PLAN_STEP_CHARS)
                        .collect(),
                )
            };
            Some(PlanStep {
                step: text("content")?,
                status: text("status")?,
            })
        })
        .collect()
}

fn opencode_written_paths(name: &str, input: &Value, cwd: Option<&str>) -> Vec<String> {
    let path = input.get("file_path").and_then(Value::as_str);
    let (Some(path), "Write" | "Edit") = (path, name) else {
        return Vec::new();
    };
    match cwd {
        Some(cwd) => vec![Path::new(cwd).join(path).to_string_lossy().into_owned()],
        // Without its `cwd` a relative path would resolve against the server's.
        None if Path::new(path).is_absolute() => vec![path.to_string()],
        None => Vec::new(),
    }
}

/// A permission ask keyed as the call it holds: its action in claude's words and first resource.
fn opencode_permission(ask: &Value) -> (String, Option<String>) {
    let action = ask
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
        .unwrap_or("tool");
    let (name, _) = hyprlayer_core::opencode::normalize_tool(action, Value::Null);
    let target = ask
        .get("resources")
        .and_then(Value::as_array)
        .and_then(|r| r.first())
        .and_then(Value::as_str)
        .map(|r| r.chars().take(TOOL_TARGET_CHARS).collect());
    (name, target)
}

fn claude_post_tool_tasks(
    tool_name: Option<&str>,
    payload: &serde_json::Map<String, Value>,
) -> (Option<AgentTask>, Option<String>) {
    use hyprlayer_core::runtime::agent_control::claude_tasks::task_label;

    let input = payload.get("tool_input");
    let response = payload.get("tool_response");
    match tool_name {
        Some("Bash") => {
            let id = response
                .and_then(|r| r.get("backgroundTaskId")?.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    response
                        .and_then(Value::as_str)
                        .and_then(extract_claude_bg_id)
                });
            (
                id.map(|id| AgentTask {
                    id,
                    label: task_label("Bash", input),
                }),
                None,
            )
        }
        Some("Monitor") => {
            let id = response
                .and_then(|r| r.get("taskId")?.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (
                id.map(|id| AgentTask {
                    id,
                    label: task_label("Monitor", input),
                }),
                None,
            )
        }
        Some("TaskStop") => {
            let id = response
                .and_then(|r| r.get("task_id")?.as_str())
                .or_else(|| input.and_then(|i| i.get("task_id")?.as_str()))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (None, id)
        }
        _ => (None, None),
    }
}

fn extract_claude_bg_id(text: &str) -> Option<String> {
    for prefix in [
        "Command running in background with ID: ",
        "moved to the background (ID: ",
    ] {
        if let Some((_, rest)) = text.split_once(prefix) {
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
    }
    None
}

fn antigravity_stop_state(
    transcript_path: Option<&str>,
    conversation_id: Option<&str>,
) -> Option<(Option<String>, Vec<AgentTask>)> {
    use hyprlayer_core::runtime::agent_control::antigravity::{
        brain_transcript_path, transcript_stop_state,
    };

    if let Some(path) = transcript_path.map(Path::new) {
        if let Some(state) = transcript_stop_state(path) {
            return Some(state);
        }
    }
    let home = dirs::home_dir()?;
    let conv_id = conversation_id?;
    transcript_stop_state(&brain_transcript_path(&home, conv_id))
}

fn antigravity_written_paths(
    tool_name: Option<&str>,
    args: Option<&Value>,
    cwd: Option<&str>,
) -> Vec<String> {
    let Some(
        "write_file"
        | "edit_file"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content",
    ) = tool_name
    else {
        return Vec::new();
    };
    let Some(args) = args else {
        return Vec::new();
    };
    let cwd = cwd.map(Path::new);
    ["Path", "TargetFile", "file_path"]
        .iter()
        .filter_map(|key| args.get(key)?.as_str())
        .filter_map(|p| match cwd {
            Some(cwd) => Some(cwd.join(p).to_string_lossy().into_owned()),
            None if Path::new(p).is_absolute() => Some(p.to_string()),
            None => None,
        })
        .collect()
}

fn written_paths(payload: &serde_json::Map<String, Value>) -> Vec<String> {
    let tool = payload.get("tool_name").and_then(Value::as_str);
    let (Some("Write" | "Edit" | "MultiEdit"), Some(input)) = (tool, payload.get("tool_input"))
    else {
        return Vec::new();
    };
    let cwd = payload.get("cwd").and_then(Value::as_str).map(Path::new);
    let edits = input.get("edits").and_then(Value::as_array);
    let mut paths: Vec<String> = std::iter::once(input.get("file_path"))
        .chain(edits.into_iter().flatten().map(|e| e.get("file_path")))
        .filter_map(|p| p?.as_str())
        // Without its `cwd` a relative path would resolve against the server's.
        .filter_map(|p| match cwd {
            Some(cwd) => Some(cwd.join(p).to_string_lossy().into_owned()),
            None => Path::new(p).is_absolute().then(|| p.to_string()),
        })
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

fn truncate(mut s: String, max_bytes: usize) -> String {
    if s.len() > max_bytes {
        let cut = (0..=max_bytes)
            .rev()
            .find(|&i| s.is_char_boundary(i))
            .unwrap_or(0);
        s.truncate(cut);
    }
    s
}

/// Changes a checkout's branch, index or files.
const MUTATING_GIT: [&str; 20] = [
    "add",
    "am",
    "apply",
    "checkout",
    "checkout-index",
    "cherry-pick",
    "clean",
    "commit",
    "merge",
    "mv",
    "pull",
    "read-tree",
    "rebase",
    "reset",
    "restore",
    "revert",
    "rm",
    "stash",
    "switch",
    "update-index",
];

const BRANCH_WRITES: [&str; 12] = [
    "-d", "-D", "-m", "-M", "-c", "-C", "-f", "--delete", "--move", "--copy", "--force", "-u",
];
/// The branch flags that reach past the branch a worktree has checked out.
const SHARED_BRANCH_WRITES: [&str; 9] = [
    "-d", "-D", "--delete", "-m", "-M", "--move", "-f", "--force", "-C",
];
const REMOTE_WRITES: [&str; 8] = [
    "add",
    "rename",
    "remove",
    "rm",
    "set-url",
    "set-head",
    "set-branches",
    "prune",
];
const CONFIG_READS: [&str; 8] = [
    "--get",
    "--get-all",
    "--get-regexp",
    "--get-urlmatch",
    "--get-color",
    "--get-colorbool",
    "--list",
    "-l",
];
const CONFIG_WRITES: [&str; 8] = [
    "--unset",
    "--unset-all",
    "--add",
    "--replace-all",
    "--rename-section",
    "--remove-section",
    "--edit",
    "-e",
];
const CONFIG_VALUED: [&str; 6] = ["-f", "--file", "--blob", "--type", "--default", "--comment"];
const GIT_ENV: [&str; 2] = ["GIT_DIR", "GIT_WORK_TREE"];
const PREFIXES: [&str; 6] = ["env", "command", "exec", "nohup", "time", "builtin"];
const DECLARES: [&str; 5] = ["export", "local", "declare", "readonly", "typeset"];
const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "dash", "ksh"];
const PATCH_HEADERS: [&str; 4] = [
    "*** Add File: ",
    "*** Update File: ",
    "*** Delete File: ",
    "*** Move to: ",
];
/// Under claude's 5 s hook timeout.
const SCOPE_BUDGET: Duration = Duration::from_secs(3);
const UNREADABLE: &str = "The Lead's guard could not read this tool call, so it is refused.";
/// Stands for what a word's expansion can't know; a bash string never holds a NUL.
const UNKNOWN: char = '\0';

/// `hyprlayer-server lead-guard <checkout> [--codex]`: the Lead's PreToolUse hook on claude, or on
/// codex with `--codex`. The Lead writes only in the workstream worktrees it owns and its scratch
/// folder: its file tools write nowhere else but claude's memory folder, and its shell may not
/// write the main checkout or another agent's worktree, nor change the project's shared `.git`
/// beyond its own branches. The guard reads the shell forms a model writes: git and file-writing
/// commands, redirects, substitutions and paths through symlinks. Code run by an interpreter
/// (`python -c`, `node -e`, `perl -e`) is not read, so the Lead's prompt rules that out.
pub async fn run_lead_guard(checkout: &str, codex: bool) -> i32 {
    let env = |name: &str| std::env::var(name).ok();
    let checkout = Path::new(checkout);
    let raw = read_stdin().unwrap_or_default();
    // A call the strictest scope lets pass needs no round trip to the server.
    let reason = match Guard::new(checkout, None, &env).refusal(&raw, codex) {
        None => None,
        Some(_) => {
            let scope = tokio::time::timeout(SCOPE_BUDGET, crate::mcp::lead_write_scope())
                .await
                .ok()
                .flatten();
            Guard::new(checkout, scope.as_ref(), &env).refusal(&raw, codex)
        }
    };
    let answer = match reason {
        Some(reason) => serde_json::json!({ "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        } }),
        // codex parses stdout as JSON after exit 0.
        None if codex => serde_json::json!({}),
        None => return 0,
    };
    let _ = writeln!(std::io::stdout(), "{answer}");
    0
}

/// The hook runs in the agent's environment, which its shell tool shares, so `env` stands in for
/// variables the command does not assign itself.
type Env = dyn Fn(&str) -> Option<String>;

/// Where a path sits in the Lead's write scope, from the most guarded to the least.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    /// The main checkout or another agent's worktree.
    Shared,
    /// Inside a `.git` in a worktree the Lead owns.
    OwnedGit,
    Owned,
    Outside,
}

struct Roots {
    /// The main checkout and the protected worktrees.
    shared: Vec<PathBuf>,
    writable: Vec<PathBuf>,
    memory_dir: Option<PathBuf>,
}

struct Guard<'a> {
    checkout: PathBuf,
    /// `None` before the scope is known, when every path counts as shared.
    roots: Option<Roots>,
    /// Folders where a write may name a file the guard can't know: scratch and the temp dirs.
    temp: Vec<PathBuf>,
    env: &'a Env,
}

impl<'a> Guard<'a> {
    fn new(checkout: &Path, scope: Option<&LeadWriteScope>, env: &'a Env) -> Self {
        let checkout = resolve(checkout);
        let known = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
            paths
                .into_iter()
                .filter(|path| path.is_absolute())
                .map(|path| resolve(&path))
                .collect()
        };
        let roots = scope.map(|scope| Roots {
            shared: known(scope.protected.clone())
                .into_iter()
                .chain([checkout.clone()])
                .collect(),
            writable: known(scope.writable.clone()),
            memory_dir: known(vec![scope.memory_dir.clone()]).pop(),
        });
        let temp = scope
            .map(|scope| scope.scratch.clone())
            .into_iter()
            .chain(
                [LEAD_SCRATCH_ENV, "TMPDIR"]
                    .into_iter()
                    .filter_map(env)
                    .map(PathBuf::from),
            )
            .chain([PathBuf::from("/tmp")])
            .collect();
        Guard {
            checkout,
            roots,
            temp: known(temp),
            env,
        }
    }

    fn place(&self, path: &Path) -> Place {
        let Some(roots) = &self.roots else {
            return Place::Shared;
        };
        let path = resolve(path);
        if roots.shared.iter().any(|root| path.starts_with(root)) {
            return Place::Shared;
        }
        roots
            .writable
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
            .map_or(Place::Outside, |inside| {
                match inside.components().any(|part| part.as_os_str() == ".git") {
                    true => Place::OwnedGit,
                    false => Place::Owned,
                }
            })
    }

    /// The file tools write in the Lead's own worktrees and, unless it's a patch, claude's memory.
    fn may_edit(&self, path: &Path, memory: bool) -> bool {
        if self.hard_linked_into_shared(path) {
            return false;
        }
        let in_memory = || {
            let memory_dir = self.roots.as_ref().and_then(|r| r.memory_dir.as_ref());
            memory && memory_dir.is_some_and(|dir| resolve(path).starts_with(dir))
        };
        match self.place(path) {
            Place::Owned => !self.hard_linked_into_shared(path),
            Place::Shared => false,
            Place::OwnedGit | Place::Outside => in_memory(),
        }
    }

    /// A shell write to an expanded `target`. One the guard can't resolve is refused, unless all
    /// it lacks is a name inside a known directory under scratch or a temp dir.
    fn write_refused(&self, at: &Path, target: &str) -> bool {
        match target.split_once(UNKNOWN) {
            None => {
                let path = at.join(target);
                (!resolve(&path).starts_with("/dev") && self.place(&path) <= Place::OwnedGit)
                    || self.hard_linked_into_shared(&path)
            }
            Some((known, tail)) => known
                .rfind('/')
                .map(|end| resolve(&at.join(&known[..=end])))
                .filter(|dir| !tail.contains("..") && self.temp.iter().any(|t| dir.starts_with(t)))
                .is_none_or(|dir| self.place(&dir) <= Place::OwnedGit),
        }
    }

    fn refusal(&self, raw: &[u8], codex: bool) -> Option<String> {
        let Ok(payload) = serde_json::from_slice::<Value>(raw) else {
            return Some(UNREADABLE.into());
        };
        let Some(tool) = payload.get("tool_name").and_then(Value::as_str) else {
            return Some(UNREADABLE.into());
        };
        let input = payload.get("tool_input");
        let text = |key: &str| input?.get(key)?.as_str();
        let cwd = payload
            .get("cwd")
            .and_then(Value::as_str)
            .map_or_else(|| self.checkout.clone(), PathBuf::from);
        let refused = match tool {
            "apply_patch" => {
                let paths = text("command").map(patch_paths).unwrap_or_default();
                let allowed = !paths.is_empty()
                    && paths
                        .iter()
                        .all(|path| self.may_edit(&cwd.join(path), false));
                (!allowed).then(|| "a patch".to_string())
            }
            "Edit" | "Write" | "NotebookEdit" => {
                let Some(path) = text("file_path").or_else(|| text("notebook_path")) else {
                    return Some(UNREADABLE.into());
                };
                (!self.may_edit(&cwd.join(path), true)).then(|| "a file edit".to_string())
            }
            "Bash" => {
                let Some(command) = text("command") else {
                    return Some(UNREADABLE.into());
                };
                let script = shell::parse(command);
                // codex may report a cwd other than the command's workdir.
                [Some(&cwd), codex.then_some(&self.checkout)]
                    .into_iter()
                    .flatten()
                    .find_map(|dir| Walk::new(self, dir).script(&script))
            }
            _ => None,
        };
        refused.map(|what| {
            format!(
                "The Lead writes only in the workstream worktrees it owns and its scratch folder \
(`$HYPRLAYER_LEAD_SCRATCH`). Refused {what}."
            )
        })
    }

    #[cfg(unix)]
    fn hard_linked_into_shared(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;

        let path = resolve(path);
        let Ok(metadata) = std::fs::metadata(&path) else {
            return false;
        };
        if metadata.nlink() <= 1 {
            return false;
        }
        let identity = (metadata.dev(), metadata.ino());
        self.roots.as_ref().is_some_and(|roots| {
            roots.shared.iter().any(|root| {
                let mut pending = vec![root.clone()];
                while let Some(current) = pending.pop() {
                    let Ok(entries) = std::fs::read_dir(current) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let candidate = entry.path();
                        if std::fs::symlink_metadata(&candidate)
                            .map(|meta| (meta.dev(), meta.ino()) == identity)
                            .unwrap_or(false)
                        {
                            return true;
                        }
                        if std::fs::symlink_metadata(&candidate)
                            .map(|meta| meta.file_type().is_dir())
                            .unwrap_or(false)
                        {
                            pending.push(candidate);
                        }
                    }
                }
                false
            })
        })
    }

    #[cfg(not(unix))]
    fn hard_linked_into_shared(&self, _path: &Path) -> bool {
        false
    }
}

fn patch_paths(patch: &str) -> Vec<&str> {
    patch
        .lines()
        .filter_map(|line| {
            PATCH_HEADERS
                .iter()
                .find_map(|header| line.strip_prefix(header))
        })
        .map(str::trim)
        .collect()
}

/// A shell as the guard follows it through one command line.
#[derive(Clone)]
struct Walk<'g> {
    guard: &'g Guard<'g>,
    at: PathBuf,
    previous: Option<PathBuf>,
    pushed: Vec<PathBuf>,
    /// What the command line assigns, with `UNKNOWN` where a value can't be known.
    vars: HashMap<String, String>,
}

impl<'g> Walk<'g> {
    fn new(guard: &'g Guard<'g>, cwd: &Path) -> Self {
        Walk {
            guard,
            at: cwd.to_path_buf(),
            previous: None,
            pushed: Vec::new(),
            vars: HashMap::new(),
        }
    }

    fn script(&mut self, script: &Script) -> Option<String> {
        let fed: Vec<usize> = script
            .0
            .iter()
            .filter(|item| reads_script_from_stdin(&item.command))
            .map(|item| item.pipeline)
            .collect();
        script.0.iter().find_map(|item| {
            let fed = fed.contains(&item.pipeline);
            match &item.command {
                Command::Subshell(inner) => self.clone().script(inner),
                Command::Simple(simple) if item.forked => self.clone().simple(simple, fed),
                Command::Simple(simple) => self.simple(simple, fed),
            }
        })
    }

    /// `fed` when a shell in its pipeline runs what it sends to stdin.
    fn simple(&mut self, simple: &Simple, fed: bool) -> Option<String> {
        let all = (simple.words.iter())
            .chain(&simple.writes)
            .chain(&simple.stdin)
            .chain(&simple.other);
        if let Some(refused) = all
            .flat_map(Word::subs)
            .find_map(|sub| self.clone().script(sub))
        {
            return Some(refused);
        }
        if let Some(target) = simple
            .writes
            .iter()
            .find(|target| self.guard.write_refused(&self.at, &self.expand(target)))
        {
            return Some(match self.expand(target).contains(UNKNOWN) {
                true => format!(
                    "a shell redirect to `{}`, which the guard cannot resolve,",
                    target.text
                ),
                false => "a shell redirect".into(),
            });
        }
        if let Some(refused) = simple
            .stdin
            .iter()
            .filter(|_| fed)
            .find_map(|body| self.clone().script(&shell::parse(&self.expand(body))))
        {
            return Some(refused);
        }
        if let Some(assigned) = assignments(&simple.words) {
            for (name, value) in assigned {
                let value = self.assigned(&value);
                self.vars.insert(name, value);
            }
            return None;
        }
        let words: Vec<String> = simple.words.iter().map(|w| self.expand(w)).collect();
        let (prefix, words) = words.split_at(program_start(&words));
        let (program, args) = words.split_first()?;
        let program = base_name(program);
        match program {
            "cd" | "pushd" => {
                self.cd(program, args);
                None
            }
            "popd" => {
                if let Some(to) = self.pushed.pop() {
                    self.previous = Some(std::mem::replace(&mut self.at, to));
                }
                None
            }
            "git" => self.git(prefix, args),
            "eval" => self.clone().script(&shell::parse(&args.join(" "))),
            sh if SHELLS.contains(&sh) => {
                shell_command(args).and_then(|command| self.clone().script(&shell::parse(command)))
            }
            "gh" if gh_checkout(args) && self.guard.place(&self.at) == Place::Shared => {
                Some("`gh pr checkout`".into())
            }
            "ln" if self.link_refused(args) => Some("`ln`".into()),
            _ => shell_writes(program, args)
                .into_iter()
                .any(|target| self.guard.write_refused(&self.at, target))
                .then(|| format!("`{program}`")),
        }
    }

    fn link_refused(&self, args: &[String]) -> bool {
        if args.iter().any(|arg| arg == "-s" || arg == "--symbolic") {
            return false;
        }
        let paths = positionals(args, &[]);
        let target = args
            .iter()
            .position(|arg| arg == "-t" || arg == "--target-directory")
            .and_then(|index| args.get(index + 1))
            .map(String::as_str)
            .or_else(|| {
                args.iter()
                    .find_map(|arg| arg.strip_prefix("--target-directory="))
            })
            .or_else(|| {
                args.iter()
                    .find_map(|arg| arg.strip_prefix("-t").filter(|path| !path.is_empty()))
            })
            .or_else(|| (paths.len() > 1).then(|| paths[paths.len() - 1]))
            .unwrap_or(".");
        let sources = if args.iter().any(|arg| {
            arg == "-t"
                || arg == "--target-directory"
                || arg.starts_with("--target-directory=")
                || (arg.starts_with("-t") && arg.len() > 2)
        }) {
            paths
                .iter()
                .filter(|path| **path != target)
                .copied()
                .collect()
        } else if paths.len() > 1 {
            paths[..paths.len() - 1].to_vec()
        } else {
            paths.clone()
        };
        if sources.is_empty() {
            return false;
        }
        sources
            .iter()
            .any(|source| self.guard.place(&self.at.join(source)) == Place::Shared)
            && self.guard.place(&self.at.join(target)) == Place::Owned
    }

    fn cd(&mut self, program: &str, args: &[String]) {
        let dir = args.iter().find(|a| *a == "-" || !a.starts_with('-'));
        // An unknown directory may be the checkout.
        let to = match dir.map(String::as_str) {
            Some("-") => Some(
                self.previous
                    .clone()
                    .unwrap_or_else(|| self.guard.checkout.clone()),
            ),
            Some(dir) => match join(&self.at, dir) {
                Some(path) => Some(path).filter(|d| d.is_dir()),
                None => Some(self.guard.checkout.clone()),
            },
            None => Some(self.lookup("HOME"))
                .filter(|home| !home.contains(UNKNOWN))
                .map(PathBuf::from),
        };
        if let Some(to) = to {
            if program == "pushd" {
                self.pushed.push(self.at.clone());
            }
            self.previous = Some(std::mem::replace(&mut self.at, to));
        }
    }

    fn git(&self, prefix: &[String], args: &[String]) -> Option<String> {
        let mut dir = Some(self.at.clone());
        let mut repos: Vec<String> = prefix
            .iter()
            .filter_map(|word| {
                let (name, value) = word.split_once('=')?;
                GIT_ENV.contains(&name).then(|| value.to_string())
            })
            .chain(
                GIT_ENV
                    .iter()
                    .filter_map(|name| self.vars.get(*name).cloned()),
            )
            .collect();
        let mut i = 0;
        let (sub, rest) = loop {
            let arg = args.get(i)?;
            let value = || args.get(i + 1).cloned().unwrap_or_else(|| UNKNOWN.into());
            match arg.as_str() {
                "-C" => {
                    dir = dir.and_then(|d| join(&d, &value()));
                    i += 2;
                }
                "--git-dir" | "--work-tree" => {
                    repos.push(value());
                    i += 2;
                }
                "-c" | "--namespace" | "--config-env" => i += 2,
                flag if flag.starts_with("--git-dir=") || flag.starts_with("--work-tree=") => {
                    repos.extend(flag.split_once('=').map(|(_, v)| v.to_string()));
                    i += 1;
                }
                flag if flag.starts_with('-') => i += 1,
                sub => break (sub, &args[i + 1..]),
            }
        };
        let place = repos
            .iter()
            .map(|repo| dir.as_ref().and_then(|d| join(d, repo)))
            .chain([dir.clone()])
            .map(|repo| repo.map_or(Place::Shared, |repo| self.guard.place(&repo)))
            .min()
            .unwrap_or(Place::Shared);
        let refused = match place {
            Place::Shared | Place::OwnedGit => changes_checkout(sub, rest),
            Place::Owned => changes_shared_git(sub, rest),
            Place::Outside => false,
        };
        refused.then(|| format!("`git {sub}`"))
    }

    /// A word as bash would expand it, with `UNKNOWN` for each part the guard can't know.
    fn expand(&self, word: &Word) -> String {
        word.parts
            .iter()
            .map(|part| match part {
                Part::Lit { text, .. } => text.clone(),
                Part::Tilde(user) if user.is_empty() => self.lookup("HOME"),
                Part::Var(name) => self.lookup(name),
                Part::Digits => "0".into(),
                Part::Tilde(_) | Part::Opaque(_) | Part::Sub(_) => UNKNOWN.into(),
            })
            .collect()
    }

    fn lookup(&self, name: &str) -> String {
        self.vars
            .get(name)
            .cloned()
            .or_else(|| (self.guard.env)(name))
            .unwrap_or_else(|| UNKNOWN.into())
    }

    fn assigned(&self, value: &Word) -> String {
        match value.parts.as_slice() {
            [Part::Sub(script)] => self.mktemp(script).unwrap_or_else(|| UNKNOWN.into()),
            _ => self.expand(value),
        }
    }

    /// The path `$(mktemp …)` prints: a known folder and a name the guard can't know.
    fn mktemp(&self, script: &Script) -> Option<String> {
        let [Item {
            command: Command::Simple(simple),
            ..
        }] = script.0.as_slice()
        else {
            return None;
        };
        let words: Vec<String> = simple.words.iter().map(|w| self.expand(w)).collect();
        let (program, args) = words.split_first()?;
        (program == "mktemp").then_some(())?;
        let mut dir = None;
        let mut template = None;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-p" => dir = args.next().cloned(),
                a if a.starts_with("--tmpdir=") => dir = a.split_once('=').map(|(_, d)| d.into()),
                a if a.starts_with("-p") => dir = Some(a[2..].into()),
                a if a.starts_with('-') => {}
                a => template = Some(a.to_string()),
            }
        }
        let tmpdir = Some(self.lookup("TMPDIR")).filter(|t| !t.is_empty() && !t.contains(UNKNOWN));
        let base = dir
            .or_else(|| template.and_then(|t| t.rfind('/').map(|end| t[..end].to_string())))
            .or(tmpdir)
            .unwrap_or_else(|| "/tmp".into());
        Some(format!("{}/{UNKNOWN}", self.at.join(base).display()))
    }
}

/// `dir` joined with an expanded word, `None` when part of the word is unknown.
fn join(dir: &Path, word: &str) -> Option<PathBuf> {
    (!word.contains(UNKNOWN)).then(|| dir.join(word))
}

fn base_name(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

/// Where the program starts, past what runs a command rather than being it: `VAR=x`,
/// `env -u X`, `command`, `nohup`, `if`, `{`.
fn program_start(words: &[String]) -> usize {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        let assignment = word.split_once('=').is_some_and(|(name, _)| is_name(name));
        let after_prefix = i > 0 && PREFIXES.contains(&words[i - 1].as_str());
        if assignment || PREFIXES.contains(&word.as_str()) || KEYWORDS.contains(&word.as_str()) {
            i += 1;
        } else if word == "-u" && i > 0 && words[i - 1] == "env" {
            i += 2;
        } else if word.starts_with('-') && after_prefix {
            i += 1;
        } else {
            break;
        }
    }
    i.min(words.len())
}

fn is_command_flag(arg: &str) -> bool {
    arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c')
}

/// The command string of `sh -c '…'` (or `-ec`, `-lc`); `None` when the shell runs a file.
fn shell_command(args: &[String]) -> Option<&str> {
    let flag = args.iter().position(|arg| is_command_flag(arg))?;
    args[flag + 1..]
        .iter()
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str)
}

/// A shell with no command and no script file, which runs whatever reaches its stdin.
fn reads_script_from_stdin(command: &Command) -> bool {
    let Command::Simple(simple) = command else {
        return false;
    };
    let words: Vec<String> = simple
        .words
        .iter()
        .map(|w| w.literal().unwrap_or_default())
        .collect();
    let words = &words[program_start(&words)..];
    words.split_first().is_some_and(|(program, args)| {
        SHELLS.contains(&base_name(program))
            && args
                .iter()
                .all(|arg| arg.starts_with('-') && !is_command_flag(arg))
    })
}

/// A command that only assigns variables, which then last for the rest of the line.
fn assignments(words: &[Word]) -> Option<Vec<(String, Word)>> {
    let declared = words
        .first()
        .and_then(Word::literal)
        .is_some_and(|w| DECLARES.contains(&w.as_str()));
    let words = &words[usize::from(declared)..];
    if words.is_empty() {
        return None;
    }
    words.iter().map(assignment).collect()
}

/// `NAME=value`, split where bash splits it.
fn assignment(word: &Word) -> Option<(String, Word)> {
    let (
        Part::Lit {
            text,
            quoted: false,
        },
        rest,
    ) = word.parts.split_first()?
    else {
        return None;
    };
    let (name, value) = text.split_once('=')?;
    if !is_name(name) {
        return None;
    }
    let head = (!value.is_empty()).then(|| Part::Lit {
        text: value.into(),
        quoted: false,
    });
    let parts = head.into_iter().chain(rest.iter().cloned()).collect();
    Some((
        name.into(),
        Word {
            parts,
            text: word.text.clone(),
        },
    ))
}

/// Writes to the project's shared `.git` beyond the branch a worktree has checked out.
fn changes_shared_git(sub: &str, rest: &[String]) -> bool {
    match sub {
        "worktree" => rest.first().is_some_and(|w| w != "list"),
        "update-ref" => true,
        "symbolic-ref" => symbolic_ref_writes(rest),
        "branch" => branch_writes(rest, true),
        "config" => config_writes(rest),
        "remote" => positionals(rest, &[])
            .first()
            .is_some_and(|verb| REMOTE_WRITES.contains(verb)),
        "tag" => tag_writes(rest),
        "stash" => true,
        "notes" | "replace" => true,
        _ => false,
    }
}

fn tag_writes(rest: &[String]) -> bool {
    rest.iter().any(|arg| BRANCH_WRITES.contains(&arg.as_str()))
        || positionals(rest, &["-m", "--message", "-F", "--file"])
            .first()
            .is_some_and(|_| !rest.iter().any(|arg| arg == "--list" || arg == "-l"))
}

fn gh_checkout(args: &[String]) -> bool {
    args.windows(2).any(|pair| pair == ["pr", "checkout"])
}

/// Changes a checkout or the refs and config it shares.
fn changes_checkout(sub: &str, rest: &[String]) -> bool {
    changes_shared_git(sub, rest)
        || match sub {
            "branch" => branch_writes(rest, false),
            _ => MUTATING_GIT.contains(&sub),
        }
}

fn branch_writes(rest: &[String], shared: bool) -> bool {
    rest.iter().any(|arg| {
        (shared && SHARED_BRANCH_WRITES.contains(&arg.as_str()))
            || (!shared && BRANCH_WRITES.contains(&arg.as_str()))
    }) || positionals(
        rest,
        &[
            "-u",
            "--set-upstream-to",
            "--format",
            "-f",
            "--contains",
            "--no-contains",
            "--merged",
            "--no-merged",
            "--sort",
            "--points-at",
        ],
    )
    .first()
    .is_some_and(|_| !rest.iter().any(|arg| arg == "--list" || arg == "-l"))
}

fn symbolic_ref_writes(rest: &[String]) -> bool {
    let deletes = rest.iter().any(|w| w == "-d" || w == "--delete");
    deletes || positionals(rest, &["-m"]).len() >= 2
}

fn config_writes(rest: &[String]) -> bool {
    let has = |flags: &[&str]| rest.iter().any(|w| flags.contains(&w.as_str()));
    if has(&CONFIG_READS) {
        return false;
    }
    let positional = positionals(rest, &CONFIG_VALUED);
    has(&CONFIG_WRITES)
        || match positional.first().copied() {
            Some("set" | "unset" | "rename-section" | "remove-section" | "edit") => true,
            Some("get" | "list") => false,
            _ => positional.len() >= 2,
        }
}

/// The arguments that are not flags, skipping the values of `valued` flags.
fn positionals<'a>(args: &'a [String], valued: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if valued.contains(&arg.as_str()) {
            args.next();
        } else if !arg.starts_with('-') {
            out.push(arg.as_str());
        }
    }
    out
}

/// The paths a file-writing command changes, for the commands a model reaches for.
fn shell_writes<'a>(program: &str, args: &'a [String]) -> Vec<&'a str> {
    match program {
        "tee" | "rm" | "rmdir" | "touch" | "mkdir" | "mv" | "shred" | "unlink" => {
            positionals(args, &[])
        }
        "truncate" => positionals(args, &["-s", "-r"]),
        "cp" | "ln" | "install" | "rsync" => {
            let target = args
                .iter()
                .position(|a| a == "-t" || a == "--target-directory")
                .and_then(|i| args.get(i + 1));
            target.map_or_else(
                || positionals(args, &[]).last().copied().into_iter().collect(),
                |t| vec![t.as_str()],
            )
        }
        "sed"
            if args
                .iter()
                .any(|a| a.starts_with("-i") || a.starts_with("--in-place")) =>
        {
            let scripted = args.iter().any(|a| a == "-e" || a == "-f");
            let mut files = positionals(args, &["-e", "-f"]);
            if !scripted && !files.is_empty() {
                files.remove(0);
            }
            files
        }
        "dd" => args.iter().filter_map(|a| a.strip_prefix("of=")).collect(),
        _ => Vec::new(),
    }
}

/// Lexically normalised, then resolved through its nearest existing ancestor, so a symlink or
/// another letter case on a case-insensitive filesystem names the same checkout.
fn resolve(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                normal.pop();
            }
            std::path::Component::CurDir => {}
            other => normal.push(other),
        }
    }
    let mut missing = Vec::new();
    let mut base = normal.as_path();
    loop {
        if let Ok(real) = base.canonicalize() {
            return missing.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                base = parent;
            }
            _ => return normal,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{trim, AgentSignal, HookEngine, PlanStep, Value};

    /// What the opencode plugin forwards: the event, and what it noted of the others.
    fn opencode(kind: &str, data: Value, extra: Value) -> Option<AgentSignal> {
        let mut report = serde_json::json!({ "type": kind, "data": data, "busy": true });
        report
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        trim(report.to_string().as_bytes(), HookEngine::Opencode, None)
    }

    fn event_tool(signal: &AgentSignal) -> (&str, Option<&str>, Option<&str>) {
        (
            signal.event.as_str(),
            signal.tool_name.as_deref(),
            signal.tool_target.as_deref(),
        )
    }

    // Payloads as opencode 2.5.1 sent them to the plugin.
    #[test]
    fn opencode_runs_map_to_claudes_lifecycle_hooks() {
        let ready = opencode("hyprlayer.ready", Value::Null, Value::Null).unwrap();
        assert_eq!(
            (ready.event.as_str(), ready.session_id),
            ("SessionStart", None)
        );
        let created = opencode(
            "session.created",
            serde_json::json!({ "sessionID": "ses_1", "slug": "lucky-comet" }),
            Value::Null,
        )
        .unwrap();
        assert_eq!(created.event, "SessionStart");
        assert_eq!(created.session_id.as_deref(), Some("ses_1"));
        let started = opencode(
            "session.execution.started",
            serde_json::json!({ "sessionID": "ses_1" }),
            serde_json::json!({ "prompt": "run echo hi" }),
        )
        .unwrap();
        assert_eq!(started.event, "UserPromptSubmit");
        assert_eq!(started.prompt.as_deref(), Some("run echo hi"));
        let done = opencode(
            "session.execution.succeeded",
            serde_json::json!({ "sessionID": "ses_1" }),
            serde_json::json!({ "reply": "ok" }),
        )
        .unwrap();
        assert_eq!(done.event, "Stop");
        assert_eq!(done.last_assistant_message.as_deref(), Some("ok"));
        let failed = opencode(
            "session.execution.failed",
            serde_json::json!({ "sessionID": "ses_1", "error": { "message": "rate limited\nretry later" } }),
            Value::Null,
        )
        .unwrap();
        assert_eq!(failed.event, "StopFailure");
        assert_eq!(failed.reason.as_deref(), Some("rate limited"));
        let esc = opencode(
            "session.execution.interrupted",
            serde_json::json!({ "sessionID": "ses_1", "reason": "user" }),
            Value::Null,
        )
        .unwrap();
        assert_eq!(esc.event, "Interrupt");
    }

    #[test]
    fn an_opencode_ask_and_its_reply_name_the_same_call() {
        let asked = serde_json::json!({
            "id": "per_1",
            "sessionID": "ses_1",
            "action": "shell",
            "resources": ["echo hi"],
            "save": ["echo *"],
            "source": { "type": "tool", "id": "call_1" },
        });
        let ask = opencode("permission.asked", asked.clone(), Value::Null).unwrap();
        assert_eq!(
            event_tool(&ask),
            ("PermissionRequest", Some("Bash"), Some("echo hi"))
        );
        let reply = opencode(
            "permission.replied",
            serde_json::json!({ "sessionID": "ses_1", "requestID": "per_1", "reply": "once" }),
            serde_json::json!({ "ask": asked }),
        )
        .unwrap();
        assert_eq!(
            event_tool(&reply),
            ("PostToolUse", Some("Bash"), Some("echo hi"))
        );
        let unknown = opencode(
            "permission.replied",
            serde_json::json!({ "sessionID": "ses_1", "requestID": "per_2", "reply": "once" }),
            Value::Null,
        );
        assert_eq!(
            unknown, None,
            "a reply to an ask it never saw names no call"
        );

        let form = serde_json::json!({ "id": "frm_1", "sessionID": "ses_1", "fields": [] });
        let question = opencode(
            "form.created",
            serde_json::json!({ "form": form.clone() }),
            Value::Null,
        )
        .unwrap();
        assert_eq!(
            event_tool(&question),
            ("PreToolUse", Some("AskUserQuestion"), None)
        );
        let answered = opencode(
            "form.replied",
            serde_json::json!({ "id": "frm_1" }),
            serde_json::json!({ "ask": form }),
        )
        .unwrap();
        assert_eq!(
            event_tool(&answered),
            ("PostToolUse", Some("AskUserQuestion"), None)
        );
    }

    #[test]
    fn an_opencode_todowrite_sets_the_plan_and_a_write_credits_its_path() {
        let todos = serde_json::json!({ "todos": [
            { "content": "List /etc/hostname", "status": "completed" },
            { "content": "Follow-up task", "status": "cancelled" },
        ] });
        let called = opencode(
            "session.tool.called",
            serde_json::json!({ "sessionID": "ses_1", "id": "call_1", "input": todos, "executed": false }),
            serde_json::json!({ "name": "todowrite" }),
        )
        .unwrap();
        assert_eq!(event_tool(&called), ("PreToolUse", Some("TodoWrite"), None));
        let plan = called.plan.expect("the todo list");
        assert_eq!(
            plan.iter()
                .map(|s| (s.step.as_str(), s.status.as_str()))
                .collect::<Vec<_>>(),
            [
                ("List /etc/hostname", "completed"),
                ("Follow-up task", "cancelled")
            ]
        );

        let shell = opencode(
            "session.tool.called",
            serde_json::json!({ "sessionID": "ses_1", "id": "call_2", "input": { "command": "ls -la" } }),
            serde_json::json!({ "name": "shell" }),
        )
        .unwrap();
        assert_eq!(
            event_tool(&shell),
            ("PreToolUse", Some("Bash"), Some("ls -la"))
        );
        assert_eq!(shell.plan, None);

        let wrote = opencode(
            "session.tool.success",
            serde_json::json!({ "sessionID": "ses_1", "id": "call_3", "content": [] }),
            serde_json::json!({
                "name": "write",
                "input": { "path": "notes/a.md", "content": "hi" },
                "cwd": "/work",
            }),
        )
        .unwrap();
        assert_eq!(
            event_tool(&wrote),
            ("PostToolUse", Some("Write"), Some("notes/a.md"))
        );
        assert_eq!(wrote.written_paths, ["/work/notes/a.md"]);
        let failed = opencode(
            "session.tool.failed",
            serde_json::json!({ "sessionID": "ses_1", "id": "call_4", "error": { "message": "declined" } }),
            serde_json::json!({ "name": "shell", "input": { "command": "rm x" } }),
        )
        .unwrap();
        assert_eq!(
            event_tool(&failed),
            ("PostToolUse", Some("Bash"), Some("rm x"))
        );
        assert!(failed.written_paths.is_empty());
    }

    #[test]
    fn opencode_subagents_and_calls_outside_the_tuis_run_send_nothing() {
        let tool = serde_json::json!({ "sessionID": "ses_kid", "id": "call_9", "input": {} });
        for kind in [
            "session.created",
            "session.execution.started",
            "session.execution.succeeded",
            "session.tool.called",
        ] {
            let named = serde_json::json!({ "subagent": true, "name": "read" });
            assert_eq!(opencode(kind, tool.clone(), named), None, "{kind}");
        }
        let ask = serde_json::json!({ "id": "per_9", "sessionID": "ses_kid", "action": "read", "resources": ["/etc/passwd"] });
        let kids_ask = opencode(
            "permission.asked",
            ask.clone(),
            serde_json::json!({ "subagent": true }),
        )
        .unwrap();
        assert_eq!(
            kids_ask.event, "PermissionRequest",
            "a subagent's ask holds the run up"
        );
        assert_eq!(kids_ask.session_id, None, "it is not the TUI's session");

        let idle = serde_json::json!({ "busy": false, "name": "read", "ask": ask });
        for kind in [
            "permission.asked",
            "permission.replied",
            "session.tool.called",
        ] {
            let data = serde_json::json!({ "sessionID": "ses_1", "id": "x", "requestID": "per_9" });
            assert_eq!(opencode(kind, data, idle.clone()), None, "{kind}");
        }
        let ended = opencode(
            "session.execution.interrupted",
            serde_json::json!({ "sessionID": "ses_1" }),
            serde_json::json!({ "busy": false }),
        );
        assert_eq!(ended.map(|s| s.event).as_deref(), Some("Interrupt"));
        assert_eq!(
            opencode("session.text.ended", Value::Null, Value::Null),
            None
        );
    }

    /// codex 0.174's `PostToolUse` for a code-mode `update_plan`, its paths left out.
    fn codex_plan_hook(tool_input: serde_json::Value) -> Vec<u8> {
        serde_json::json!({
            "session_id": "01a26610-ecba-7cf0-8d0a-dc11102bed83",
            "turn_id": "01a26610-ef26-7df0-aa77-c1a86f4ceb29",
            "hook_event_name": "PostToolUse",
            "model": "gpt-6.2-sol",
            "permission_mode": "default",
            "tool_name": "update_plan",
            "tool_input": tool_input,
            "tool_response": "Plan updated",
            "tool_use_id": "exec-485d3adc-1581-40d6-b3da-c3986295230b",
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn a_codex_update_plan_hook_carries_its_plan() {
        let raw = codex_plan_hook(serde_json::json!({ "plan": [
            { "step": "Write a C program that prints Hello, world!", "status": "in_progress" },
            { "step": "Compile the program with a C compiler.", "status": "pending" },
        ]}));
        let step = |step: &str, status: &str| PlanStep {
            step: step.into(),
            status: status.into(),
        };
        assert_eq!(
            trim(&raw, HookEngine::Codex, None).unwrap().plan,
            Some(vec![
                step("Write a C program that prints Hello, world!", "in_progress"),
                step("Compile the program with a C compiler.", "pending"),
            ])
        );
        assert_eq!(
            trim(&raw, HookEngine::Claude, None).unwrap().plan,
            None,
            "only codex's plan tool"
        );
    }

    #[test]
    fn a_malformed_update_plan_input_carries_no_plan() {
        let too_long = serde_json::json!({ "plan":
            vec![serde_json::json!({ "step": "s", "status": "pending" }); super::MAX_PLAN_STEPS + 1]
        });
        for input in [
            serde_json::json!("plan"),
            serde_json::json!({}),
            serde_json::json!({ "plan": "steps" }),
            serde_json::json!({ "plan": [{ "step": "a" }] }),
            serde_json::json!({ "plan": [{ "step": 1, "status": "pending" }] }),
            too_long,
        ] {
            let signal = trim(&codex_plan_hook(input.clone()), HookEngine::Codex, None).unwrap();
            assert_eq!(signal.plan, None, "{input}");
        }
    }

    #[test]
    fn without_the_server_a_leads_worktree_is_refused_and_a_users_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        super::git(repo, &["init", "--quiet", "--initial-branch=main"]).unwrap();
        super::git(
            repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ]
            .into_iter()
            .chain(["commit", "--quiet", "--allow-empty", "--message=base"])
            .collect::<Vec<_>>(),
        )
        .unwrap();

        let refused = super::fallback_worktree(repo, "lead", true).unwrap_err();

        assert!(refused.contains("Lead's worktree"), "{refused}");
        assert!(!repo.join(".claude/worktrees/lead").exists());
        let made = super::fallback_worktree(repo, "user", false).unwrap();
        assert!(Path::new(&made).join(".git").exists());
    }

    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn process_env(name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn checkout() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("README.md"), "x").unwrap();
        let repo = repo.canonicalize().unwrap();
        (dir, repo)
    }

    /// The guard with a scope that protects only the checkout.
    fn refusal(payload: Value, checkout: &Path, env: &Env) -> Option<String> {
        let scope = LeadWriteScope::default();
        Guard::new(checkout, Some(&scope), env).refusal(payload.to_string().as_bytes(), false)
    }

    fn bash(command: &str, cwd: &Path, checkout: &Path) -> Option<String> {
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "cwd": cwd,
            "tool_input": { "command": command },
        });
        refusal(payload, checkout, &process_env)
    }

    #[test]
    fn git_that_is_not_the_first_word_is_refused() {
        let (_dir, repo) = checkout();
        for command in [
            "FOO=1 git commit -m x",
            "env git commit -m x",
            "env -u HOME FOO=1 git commit -m x",
            "command git commit -m x",
            "/usr/bin/git commit -m x",
            "(git commit -m x)",
            "{ git commit -m x; }",
            "sh -c \"git commit -m x\"",
            "bash -c 'cd src && git commit -m x'",
            "bash -ec 'git commit -m x'",
            "eval \"git commit -m x\"",
            "nohup git switch main",
        ] {
            assert!(bash(command, &repo, &repo).is_some(), "{command}");
        }
    }

    #[test]
    fn git_inside_shell_keywords_is_refused() {
        let (_dir, repo) = checkout();
        for command in [
            "if true; then git commit -m x; fi",
            "if false; then :; else git commit -m x; fi",
            "for f in a; do git add $f; done",
            "while true; do git switch main; break; done",
            "! git commit -m x",
        ] {
            assert!(bash(command, &repo, &repo).is_some(), "{command}");
        }
    }

    #[test]
    fn the_directory_a_cd_leaves_the_shell_in_is_tracked() {
        let (dir, repo) = checkout();
        let outside = dir.path().canonicalize().unwrap();
        let (repo_s, outside_s) = (repo.display(), outside.display());
        for command in [
            "cd /nonexistent-hyprlayer; git commit -m x".to_string(),
            "cd /nonexistent-hyprlayer 2>/dev/null; echo hi > README.md".to_string(),
            format!("cd {outside_s}; cd -; git commit -m x"),
            format!("pushd {outside_s}; popd; git commit -m x"),
            format!("cd {outside_s} && cd {repo_s} && cd {outside_s} && cd - && git add -A"),
            "cd -; git commit -m x".to_string(),
            format!("(cd {outside_s}); git commit -m x"),
            format!("cd {outside_s} | true; git commit -m x"),
        ] {
            assert!(bash(&command, &repo, &repo).is_some(), "{command}");
        }
        for command in [
            format!("cd {repo_s}; cd {outside_s}; git commit -m x"),
            format!("pushd {outside_s}; git commit -m x"),
            format!(
                "cd {repo_s} && pushd {outside_s} && popd && pushd {outside_s} && git commit -m x"
            ),
            format!("cd -P {outside_s} && git commit -m x"),
        ] {
            assert_eq!(bash(&command, &repo, &repo), None, "{command}");
        }
    }

    #[test]
    fn ref_and_worktree_plumbing_is_refused() {
        let (_dir, repo) = checkout();
        for command in [
            "git update-ref refs/heads/main HEAD~1",
            "git symbolic-ref HEAD refs/heads/other",
            "git worktree add ../wt",
            "git read-tree -u --reset HEAD~1",
            "git branch -f main HEAD~1",
            "git branch -D old",
        ] {
            assert!(bash(command, &repo, &repo).is_some(), "{command}");
        }
    }

    #[test]
    fn every_redirect_spelling_is_refused() {
        let (_dir, repo) = checkout();
        for command in [
            "echo hi>README.md",
            "echo hi >| README.md",
            "echo hi >&README.md",
            "echo hi &> README.md",
            "echo hi >>README.md",
            "echo hi 1>README.md",
            "cat <>README.md",
        ] {
            assert!(bash(command, &repo, &repo).is_some(), "{command}");
        }
    }

    #[test]
    fn file_writing_commands_are_refused() {
        let (_dir, repo) = checkout();
        for command in [
            "sed -i.bak s/a/b/ README.md",
            "sed -i -e s/a/b/ README.md",
            "printf x | tee README.md",
            "cp /etc/hosts README.md",
            "mv README.md /tmp/x",
            "rm README.md",
            "touch new.txt",
            "mkdir src/new",
            "ln -s /etc/hosts link",
            "truncate -s 0 README.md",
            "dd if=/dev/zero of=README.md count=1",
        ] {
            assert!(bash(command, &repo, &repo).is_some(), "{command}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_into_the_checkout_is_the_checkout() {
        let (dir, repo) = checkout();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&repo, &link).unwrap();
        let outside = dir.path();
        let link = link.display();
        assert!(bash(&format!("echo hi > {link}/README.md"), outside, &repo).is_some());
        assert!(bash(&format!("git -C {link} commit -m x"), outside, &repo).is_some());
        assert!(bash(&format!("cd {link} && git commit -m x"), outside, &repo).is_some());
        assert!(bash(&format!("echo hi > {link}/new/deeper.txt"), outside, &repo).is_some());
    }

    #[test]
    fn a_payload_the_guard_cannot_read_is_refused() {
        let (_dir, repo) = checkout();
        let array = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": ["rm x"]}});
        assert!(refusal(array, &repo, &no_env).is_some());
        let no_path = serde_json::json!({"tool_name": "Write", "tool_input": {}});
        assert!(refusal(no_path, &repo, &no_env).is_some());
        let scope = LeadWriteScope::default();
        let guard = Guard::new(&repo, Some(&scope), &no_env);
        assert!(guard.refusal(b"not json", false).is_some());
    }

    #[test]
    fn reads_and_work_outside_the_checkout_pass() {
        let (dir, repo) = checkout();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let elsewhere = elsewhere.canonicalize().unwrap();
        for command in [
            "git status",
            "git log --oneline -5 | head",
            "git diff HEAD~1 > /tmp/x.diff",
            "git branch",
            "git branch --list 'feat/*'",
            "git worktree list",
            "rg -n foo src 2>&1",
            "cat README.md 2>/dev/null",
            "ls -la >/dev/null 2>&1",
            "gh pr view 1 --json title",
            "git push origin main",
            "git push origin v1",
            "gh pr merge 1 --squash",
            "gh api -X PUT repos/owner/repo/pulls/1/merge",
            "gh release create v1",
            "echo done >&2",
            "sed -n 1,20p README.md",
            "FOO=1 cargo metadata --format-version 1",
        ] {
            assert_eq!(bash(command, &repo, &repo), None, "{command}");
        }
        let wt = elsewhere.display();
        for command in [
            format!("git -C {wt} commit -m x"),
            format!("cd {wt} && git commit -m x && echo hi > notes.md"),
            format!("cp README.md {wt}/copy.md"),
            format!("sed -i s/a/b/ {wt}/file.txt"),
        ] {
            assert_eq!(bash(&command, &repo, &repo), None, "{command}");
        }
        let other = serde_json::json!({"tool_name": "Read", "tool_input": {"file_path": "x"}});
        assert_eq!(refusal(other, &repo, &no_env), None);
    }

    #[test]
    fn quoted_and_escaped_operators_are_text() {
        let (_dir, repo) = checkout();
        for command in [
            "rg 'a|rm -rf' src",
            "rg \"a|b\" src; rg 'x;y' src",
            "git log --format='%h -> %s'",
            "git log --format=\"%h -> %s\" -3",
            "jq 'select(.n > 1)' README.md",
            "echo 'a & b > c'",
            "echo a\\>b \\| c",
            "grep -E '(foo)>bar' README.md",
            "awk '{ print $1 > \"/dev/stderr\" }' README.md",
        ] {
            assert_eq!(bash(command, &repo, &repo), None, "{command}");
        }
        assert!(bash("echo 'a > b' > README.md", &repo, &repo).is_some());
        assert!(bash("echo \"x\"> README.md", &repo, &repo).is_some());
    }

    #[test]
    fn heredoc_bodies_comments_and_tests_are_not_commands() {
        let (_dir, repo) = checkout();
        for command in [
            "cat <<'EOF'\necho hi > README.md\ngit commit -m x\nEOF",
            "cat > /tmp/note.md <<EOF\nrm README.md; a > b\nEOF\necho done",
            "cat <<-EOF | head\n\tgit switch main\n\tEOF",
            "ls # > README.md",
            "echo hi # && git commit -m x",
            "[[ a > b ]] && echo yes",
            "if [[ $a > $b ]]; then echo yes; fi",
            "(( x > 0 )) && echo yes",
            "for (( i = 0; i > -1; i-- )); do break; done",
            "echo $(( 3 > 2 ))",
        ] {
            assert_eq!(bash(command, &repo, &repo), None, "{command}");
        }
    }

    #[test]
    fn what_a_shell_reads_from_a_heredoc_is_checked() {
        let (_dir, repo) = checkout();
        for command in [
            "bash <<'EOF'\ngit commit -m x\nEOF",
            "sh -s <<EOF\necho hi > README.md\nEOF",
            "cat <<'EOF' | sh\ngit switch main\nEOF",
            "bash <<< 'git commit -m x'",
            "cat <<EOF\n$(git commit -m x)\nEOF",
        ] {
            assert!(bash(command, &repo, &repo).is_some(), "{command}");
        }
    }

    #[test]
    fn substitutions_run_their_commands() {
        let (_dir, repo) = checkout();
        for command in [
            "x=$(git commit -m y)",
            "echo `git commit -m y`",
            "echo \"$(touch README.md)\"",
            "echo \"$(echo $(rm README.md))\"",
            "diff <(git switch main) /dev/null",
            "echo ${x:-$(git commit -m y)}",
            "[[ -n $(git commit -m y) ]]",
        ] {
            assert!(bash(command, &repo, &repo).is_some(), "{command}");
        }
        assert_eq!(bash("x=$(git rev-parse HEAD); echo $x", &repo, &repo), None);
    }

    fn bash_at_home(command: &str) -> Option<String> {
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "cwd": "/home/u/repo",
            "tool_input": { "command": command },
        });
        let env = |name: &str| (name == "HOME").then(|| "/home/u".to_string());
        refusal(payload, Path::new("/home/u/repo"), &env)
    }

    #[test]
    fn a_redirect_outside_the_checkout_through_home_or_a_variable_goes() {
        for command in [
            "M=/home/u/.claude/memory; cat > $M/fleet.md <<'EOF'\nhi\nEOF",
            "f=~/.claude/settings.json; jq . \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"",
            "echo hi > ~/notes.txt",
            "echo hi > ${HOME}/notes.txt",
            "export D=/tmp/out; echo hi >> \"${D}/log\"",
            "cd /tmp && echo hi > x.txt",
            "ls 2>/dev/null > /tmp/list",
            "git -C ~/other commit -m x",
        ] {
            assert_eq!(bash_at_home(command), None, "{command}");
        }
    }

    #[test]
    fn a_redirect_that_lands_in_the_checkout_or_cannot_be_resolved_is_refused() {
        for command in [
            "echo hi > README.md",
            "echo hi > ~/repo/README.md",
            "R=~/repo; echo hi > $R/src/main.rs",
            "cd ~/repo/src && echo hi > x.rs",
            "echo hi > $UNSET/x",
            "echo hi > \"$(mktemp)\"",
            "echo hi > ${R:-/tmp}/x",
            "echo hi > ~someone/x",
            "D=$(pwd); echo hi > $D/x",
            "cd $SOMEWHERE && echo hi > x",
            "git -C ~/repo commit -m x",
            "git -C $UNSET commit -m x",
            "git --git-dir=/home/u/repo/.git commit -m x",
            "GIT_DIR=/home/u/repo/.git git -C /tmp commit -m x",
        ] {
            assert!(bash_at_home(command).is_some(), "{command}");
        }
    }

    #[test]
    fn a_temp_file_with_an_unknown_name_may_be_written() {
        let (dir, repo) = checkout();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let tmpdir = dir.path().join("tmpdir");
        std::fs::create_dir_all(&tmpdir).unwrap();
        let (scratch_s, tmpdir_s) = (scratch.display().to_string(), tmpdir.display().to_string());
        let env = move |name: &str| match name {
            "HYPRLAYER_LEAD_SCRATCH" => Some(scratch_s.clone()),
            "TMPDIR" => Some(tmpdir_s.clone()),
            _ => None,
        };
        let run = |command: &str| {
            let payload = serde_json::json!({
                "tool_name": "Bash",
                "cwd": repo,
                "tool_input": { "command": command },
            });
            refusal(payload, &repo, &env)
        };
        for command in [
            "echo hi > /tmp/out.$$",
            "echo hi > /tmp/run-$RANDOM.log 2> /tmp/err.$!",
            "f=$(mktemp); echo hi > \"$f\" && rm -f \"$f\"",
            "d=\"$(mktemp -d)\"; echo hi > $d/x.txt; rm -rf \"$d\"",
            "d=$(mktemp -d -t lead.XXXX); touch $d/a",
            "echo hi > $HYPRLAYER_LEAD_SCRATCH/notes.md",
            "echo hi > \"$TMPDIR/x\"",
            "echo hi > /tmp/$UNSET.txt",
            "echo hi > $HYPRLAYER_LEAD_SCRATCH/$(date +%s)/x",
        ] {
            assert_eq!(run(command), None, "{command}");
        }
        for command in [
            "echo hi > README$$",
            "echo hi > /tmp/$UNSET/../../README.md",
            "f=$(mktemp -p src); echo hi > $f",
            "rm -rf $UNSET",
            "echo hi > $UNSET",
        ] {
            assert!(run(command).is_some(), "{command}");
        }
    }

    struct Project {
        _dir: tempfile::TempDir,
        repo: PathBuf,
        /// A worktree the Lead owns.
        wt: PathBuf,
        /// Another agent's worktree.
        other: PathBuf,
        scratch: PathBuf,
        memory: PathBuf,
        outside: PathBuf,
    }

    impl Project {
        fn new() -> Self {
            let (dir, repo) = checkout();
            let make = |name: &str| {
                let path = dir.path().join(name);
                std::fs::create_dir_all(&path).unwrap();
                path.canonicalize().unwrap()
            };
            let (wt, other, scratch) = (make("wt"), make("other"), make("scratch"));
            let (memory, outside) = (make("memory"), make("outside"));
            Project {
                _dir: dir,
                repo,
                wt,
                other,
                scratch,
                memory,
                outside,
            }
        }

        fn scope(&self) -> LeadWriteScope {
            LeadWriteScope {
                writable: vec![self.scratch.clone(), self.wt.clone()],
                protected: vec![self.other.clone()],
                scratch: self.scratch.clone(),
                memory_dir: self.memory.clone(),
            }
        }

        fn call(&self, tool: &str, input: Value, cwd: &Path, codex: bool) -> Option<String> {
            let payload = serde_json::json!({ "tool_name": tool, "cwd": cwd, "tool_input": input });
            let scope = self.scope();
            Guard::new(&self.repo, Some(&scope), &no_env)
                .refusal(payload.to_string().as_bytes(), codex)
        }

        fn edit(&self, path: &Path) -> Option<String> {
            self.call(
                "Edit",
                serde_json::json!({ "file_path": path }),
                &self.repo,
                false,
            )
        }

        fn patch(&self, patch: &str, cwd: &Path) -> Option<String> {
            self.call(
                "apply_patch",
                serde_json::json!({ "command": patch }),
                cwd,
                true,
            )
        }

        fn bash(&self, command: &str, cwd: &Path) -> Option<String> {
            self.call(
                "Bash",
                serde_json::json!({ "command": command }),
                cwd,
                false,
            )
        }
    }

    #[test]
    fn file_tools_write_only_in_owned_worktrees_and_memory() {
        let p = Project::new();
        assert_eq!(p.edit(&p.wt.join("src/lib.rs")), None);
        assert_eq!(p.edit(&p.scratch.join("plan.md")), None);
        assert_eq!(p.edit(&p.memory.join("MEMORY.md")), None);
        for path in [
            p.repo.join("README.md"),
            p.other.join("a.rs"),
            p.outside.join("a.rs"),
            p.wt.join(".git"),
            p.wt.join("sub/.git/config"),
            p.wt.join("../repo/README.md"),
        ] {
            assert!(p.edit(&path).is_some(), "{}", path.display());
        }
        let notebook = serde_json::json!({ "notebook_path": p.wt.join("n.ipynb") });
        assert_eq!(p.call("NotebookEdit", notebook, &p.repo, false), None);
        let relative = serde_json::json!({ "file_path": "src/lib.rs" });
        assert_eq!(p.call("Write", relative.clone(), &p.wt, false), None);
        assert!(p.call("Write", relative, &p.repo, false).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_an_owned_worktree_is_where_it_points() {
        let p = Project::new();
        std::os::unix::fs::symlink(&p.repo, p.wt.join("back")).unwrap();
        assert!(p.edit(&p.wt.join("back/README.md")).is_some());
        assert!(p
            .bash(&format!("echo hi > {}/back/x", p.wt.display()), &p.outside)
            .is_some());
    }

    #[test]
    fn a_patch_writes_only_in_owned_worktrees() {
        let p = Project::new();
        let patch = |headers: &str| format!("*** Begin Patch\n{headers}\n*** End Patch");
        let wt = p.wt.display();
        for body in [
            format!("*** Update File: {wt}/src/lib.rs\n@@\n-a\n+b"),
            format!("*** Add File: {wt}/new.rs\n+x"),
            format!("*** Update File: {wt}/a.rs\n*** Move to: {wt}/b.rs"),
        ] {
            assert_eq!(p.patch(&patch(&body), &p.outside), None, "{body}");
        }
        assert_eq!(p.patch(&patch("*** Add File: notes.md\n+x"), &p.wt), None);
        for body in [
            format!(
                "*** Update File: {wt}/a.rs\n*** Move to: {}/a.rs",
                p.repo.display()
            ),
            format!("*** Delete File: {}/x", p.other.display()),
            format!("*** Add File: {}/MEMORY.md\n+x", p.memory.display()),
            format!("*** Add File: {wt}/.git/hooks/pre-commit\n+x"),
            "*** Begin Patch".to_string(),
        ] {
            assert!(p.patch(&patch(&body), &p.wt).is_some(), "{body}");
        }
        assert!(p
            .patch(&patch("*** Add File: README.md\n+x"), &p.repo)
            .is_some());
        assert!(p.patch("no headers here", &p.wt).is_some());
    }

    #[test]
    fn git_in_an_owned_worktree_keeps_to_its_branch() {
        let p = Project::new();
        let wt = p.wt.display();
        for command in [
            "git commit -am x",
            "git add -A",
            "git rebase origin/main",
            "git switch -c feat/x",
            "git reset --hard HEAD~1",
            "git branch -u origin/feat",
            "git worktree list",
            "git config --get user.name",
            "git config user.name",
            "git config --list --show-origin",
            "git symbolic-ref --short HEAD",
            "git remote -v",
            "git remote get-url origin",
            "git push -u origin HEAD",
        ] {
            assert_eq!(p.bash(command, &p.wt), None, "{command}");
            assert_eq!(
                p.bash(&format!("git -C {wt} {}", &command[4..]), &p.repo),
                None,
                "{command}"
            );
        }
        assert_eq!(p.bash("git fetch origin", &p.wt), None);
        assert!(p.bash("git tag release", &p.wt).is_some());
        for command in [
            "git worktree add ../x",
            "git worktree remove ../other",
            "git update-ref refs/heads/main HEAD",
            "git symbolic-ref HEAD refs/heads/main",
            "git branch -D main",
            "git branch -f main HEAD",
            "git branch -m main old",
            "git stash push -m save",
            "git config user.email x@y",
            "git config --unset core.hooksPath",
            "git config set core.hooksPath /tmp",
            "git config --add remote.origin.fetch x",
            "git remote set-url origin x",
            "git remote add fork x",
        ] {
            assert!(p.bash(command, &p.wt).is_some(), "{command}");
        }
    }

    #[test]
    fn the_checkout_and_other_worktrees_stay_read_only() {
        let p = Project::new();
        for command in [
            "git config --get remote.origin.url",
            "git config -l",
            "git config core.bare",
            "git status --short",
        ] {
            assert_eq!(p.bash(command, &p.repo), None, "{command}");
        }
        for cwd in [&p.repo, &p.other] {
            for command in [
                "git commit -m x",
                "git config user.name x",
                "git config --replace-all user.name x",
                "echo hi > notes.md",
                "touch a",
                "git tag release",
                "git branch new-branch",
                "gh pr checkout 1",
            ] {
                assert!(
                    p.bash(command, cwd).is_some(),
                    "{command} in {}",
                    cwd.display()
                );
            }
        }
        assert_eq!(p.bash("git fetch origin", &p.repo), None);
        assert_eq!(p.bash("git fetch origin", &p.other), None);
        let other = p.other.display();
        assert!(p
            .bash(&format!("git -C {other} switch main"), &p.wt)
            .is_some());
        assert!(p.bash(&format!("rm -rf {other}/src"), &p.outside).is_some());
        assert!(p.bash("echo hi > .git/config", &p.wt).is_some());
        for command in [
            "echo hi > notes.md",
            "git init && git commit --allow-empty -m x",
            "git config user.name x",
        ] {
            assert_eq!(p.bash(command, &p.outside), None, "{command}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_to_shared_files_are_not_editable() {
        let p = Project::new();
        std::fs::hard_link(p.repo.join("README.md"), p.wt.join("README.md")).unwrap();
        assert!(p.edit(&p.wt.join("README.md")).is_some());
        assert!(p.bash("echo changed > README.md", &p.wt).is_some());
        assert!(p
            .bash(
                &format!("ln {}/README.md {}/copy", p.repo.display(), p.wt.display()),
                &p.outside
            )
            .is_some());
        assert!(p
            .bash(&format!("ln {}/README.md", p.repo.display()), &p.wt)
            .is_some());
        assert!(p
            .bash(
                &format!("ln -t {} {}/README.md", p.wt.display(), p.repo.display()),
                &p.outside
            )
            .is_some());
        assert!(p
            .bash(
                &format!("ln -t{} {}/README.md", p.wt.display(), p.repo.display()),
                &p.outside
            )
            .is_some());
        assert!(p
            .bash(
                &format!(
                    "ln --target-directory={} {}/README.md",
                    p.wt.display(),
                    p.repo.display()
                ),
                &p.outside
            )
            .is_some());
        assert!(p
            .bash(
                &format!(
                    "ln {}/other {}/README.md {}/multi",
                    p.outside.display(),
                    p.repo.display(),
                    p.wt.display()
                ),
                &p.outside
            )
            .is_some());
        std::fs::hard_link(p.repo.join("README.md"), p.memory.join("README.md")).unwrap();
        assert!(p.edit(&p.memory.join("README.md")).is_some());
        assert_eq!(p.bash("ln -s ../repo/README.md link", &p.wt), None);
    }

    #[test]
    fn codex_shell_commands_are_also_read_from_the_checkout() {
        let p = Project::new();
        let codex = |command: &str, cwd: &Path| {
            p.call("Bash", serde_json::json!({ "command": command }), cwd, true)
        };
        for command in ["git commit -m x", "git switch main", "echo hi > notes.md"] {
            assert_eq!(p.bash(command, &p.wt), None, "{command}");
            assert!(codex(command, &p.wt).is_some(), "{command}");
        }
        let wt = p.wt.display();
        for command in [
            format!("git -C {wt} commit -m x"),
            format!("cd {wt} && echo hi > notes.md"),
            "git log --oneline | head".to_string(),
        ] {
            assert_eq!(codex(&command, &p.outside), None, "{command}");
        }
    }

    #[test]
    fn without_a_scope_file_tools_are_refused_and_the_checkout_stays_guarded() {
        let p = Project::new();
        let unreachable = LeadWriteScope::default();
        let guard = Guard::new(&p.repo, Some(&unreachable), &no_env);
        let call = |tool: &str, input: Value| {
            let payload =
                serde_json::json!({ "tool_name": tool, "cwd": p.repo, "tool_input": input });
            guard.refusal(payload.to_string().as_bytes(), false)
        };
        let edit = serde_json::json!({ "file_path": p.wt.join("a.rs") });
        assert!(call("Edit", edit).is_some());
        assert!(call("Bash", serde_json::json!({ "command": "git commit -m x" })).is_some());
        let tmp = serde_json::json!({ "command": "git diff > /tmp/x.diff" });
        assert_eq!(call("Bash", tmp.clone()), None);
        let strict = Guard::new(&p.repo, None, &no_env);
        let payload = serde_json::json!({ "tool_name": "Bash", "cwd": p.repo, "tool_input": tmp });
        assert!(strict
            .refusal(payload.to_string().as_bytes(), false)
            .is_some());
        let read = serde_json::json!({ "tool_name": "Bash", "cwd": p.repo, "tool_input": { "command": "rg -n 'a > b' src 2>/dev/null" } });
        assert_eq!(strict.refusal(read.to_string().as_bytes(), false), None);
    }

    #[test]
    fn antigravity_hooks_fold_camel_case_payloads_and_read_last_reply() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"hello"}"#,
                "\n",
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"done!"}"#,
                "\n",
            ),
        )
        .unwrap();

        let start = serde_json::json!({
            "conversationId": "conv-1",
            "modelName": "gemini-4-neon-high",
            "hookEventName": "SessionStart",
        });
        let sig = trim(
            start.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("SessionStart".into()),
        )
        .unwrap();
        assert_eq!(sig.event, "SessionStart");
        assert_eq!(sig.session_id.as_deref(), Some("conv-1"));
        assert_eq!(sig.model.as_deref(), Some("gemini-4-neon-high"));

        let first_inv = serde_json::json!({
            "conversationId": "conv-1",
            "invocationNum": 0,
            "lastUserInput": "Fix the build",
            "hookEventName": "PreInvocation",
        });
        let sig = trim(
            first_inv.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("PreInvocation".into()),
        )
        .unwrap();
        assert_eq!(sig.event, "UserPromptSubmit");
        assert_eq!(sig.prompt.as_deref(), Some("Fix the build"));

        let second_inv = serde_json::json!({
            "conversationId": "conv-1",
            "invocationNum": 2,
            "hookEventName": "PreInvocation",
        });
        assert!(trim(
            second_inv.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("PreInvocation".into()),
        )
        .is_none());

        let post = serde_json::json!({
            "conversationId": "conv-1",
            "cwd": "/ws",
            "toolCall": {
                "id": "t1",
                "name": "edit_file",
                "args": { "Path": "src/main.rs" }
            },
        });
        let sig = trim(
            post.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("PostToolUse".into()),
        )
        .unwrap();
        assert_eq!(sig.event, "PostToolUse");
        assert_eq!(sig.tool_name.as_deref(), Some("edit_file"));
        assert_eq!(sig.tool_target.as_deref(), Some("src/main.rs"));
        assert_eq!(sig.written_paths, vec!["/ws/src/main.rs".to_string()]);

        let stop = serde_json::json!({
            "conversationId": "conv-1",
            "terminationReason": "NO_TOOL_CALL",
            "transcriptPath": transcript,
        });
        let sig = trim(
            stop.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("Stop".into()),
        )
        .unwrap();
        assert_eq!(sig.event, "Stop");
        assert_eq!(sig.last_assistant_message.as_deref(), Some("done!"));

        let cancel = serde_json::json!({
            "conversationId": "conv-1",
            "terminationReason": "USER_CANCELED",
        });
        let sig = trim(
            cancel.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("Stop".into()),
        )
        .unwrap();
        assert_eq!(sig.event, "Interrupt");

        let err = serde_json::json!({
            "conversationId": "conv-1",
            "terminationReason": "ERROR",
            "error": "rate limit\ndetails",
        });
        let sig = trim(
            err.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("Stop".into()),
        )
        .unwrap();
        assert_eq!(sig.event, "StopFailure");
        assert_eq!(sig.reason.as_deref(), Some("rate limit"));
    }

    #[test]
    fn a_long_last_reply_reaches_the_server_whole_for_every_engine() {
        let long_reply = (0..1200)
            .map(|i| format!("paragraph {i:04}: a long essay keeps going past four KiB"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(long_reply.len() > 16 * 1024);

        for engine in [HookEngine::Claude, HookEngine::Codex] {
            let payload = serde_json::json!({
                "hook_event_name": "Stop",
                "session_id": "s1",
                "last_assistant_message": long_reply,
            });
            let sig = trim(payload.to_string().as_bytes(), engine, Some("Stop".into())).unwrap();
            assert_eq!(
                sig.last_assistant_message.as_deref(),
                Some(long_reply.as_str())
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        let line = serde_json::json!({
            "step_index": 0,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "content": long_reply,
        })
        .to_string();
        std::fs::write(&transcript, format!("{line}\n")).unwrap();
        let agy = serde_json::json!({
            "conversationId": "c1",
            "terminationReason": "NO_TOOL_CALL",
            "transcriptPath": transcript,
        });
        let sig = trim(
            agy.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("Stop".into()),
        )
        .unwrap();
        assert_eq!(
            sig.last_assistant_message.as_deref(),
            Some(long_reply.as_str())
        );
    }

    #[test]
    fn a_reply_past_the_hook_cap_is_cut_with_its_marker() {
        let huge = "word ".repeat(HOOK_REPLY_BYTES / 4);
        let payload = serde_json::json!({
            "hook_event_name": "Stop",
            "last_assistant_message": huge,
        });
        let sig = trim(
            payload.to_string().as_bytes(),
            HookEngine::Claude,
            Some("Stop".into()),
        )
        .unwrap();
        let reply = sig.last_assistant_message.unwrap();
        assert!(reply.len() <= HOOK_REPLY_BYTES);
        assert!(reply.ends_with(&format!("\n…(truncated, {} bytes total)", huge.len())));
    }

    #[test]
    fn claude_and_antigravity_hooks_report_background_task_signals() {
        // Claude PostToolUse for background Bash.
        let bash = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "session_id": "s1",
            "transcript_path": "/tmp/s1.jsonl",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test -j 4", "description": "Run tests", "run_in_background": true },
            "tool_response": { "stdout": "", "backgroundTaskId": "b123" }
        });
        let sig = trim(
            bash.to_string().as_bytes(),
            HookEngine::Claude,
            Some("PostToolUse".into()),
        )
        .unwrap();
        assert_eq!(sig.transcript_path.as_deref(), Some("/tmp/s1.jsonl"));
        assert_eq!(
            sig.task_started,
            Some(AgentTask {
                id: "b123".into(),
                label: "Run tests".into(),
            })
        );

        // Claude PostToolUse for Monitor.
        let mon = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "session_id": "s1",
            "tool_name": "Monitor",
            "tool_input": { "command": "watch-build", "description": "Build progress" },
            "tool_response": { "taskId": "m456", "timeoutMs": 1800000 }
        });
        let sig = trim(
            mon.to_string().as_bytes(),
            HookEngine::Claude,
            Some("PostToolUse".into()),
        )
        .unwrap();
        assert_eq!(
            sig.task_started,
            Some(AgentTask {
                id: "m456".into(),
                label: "Monitor: Build progress".into(),
            })
        );

        // Claude PostToolUse for TaskStop.
        let stop_task = serde_json::json!({
            "hook_event_name": "PostToolUse",
            "session_id": "s1",
            "tool_name": "TaskStop",
            "tool_input": { "task_id": "b123" },
            "tool_response": { "task_id": "b123", "message": "Successfully stopped task: b123" }
        });
        let sig = trim(
            stop_task.to_string().as_bytes(),
            HookEngine::Claude,
            Some("PostToolUse".into()),
        )
        .unwrap();
        assert_eq!(sig.task_stopped.as_deref(), Some("b123"));

        // Antigravity Stop hook reads pending background tasks from transcript.jsonl.
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        let lines = [
            serde_json::json!({
                "step_index": 0,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "RUNNING",
                "content": "Created At: now\nTool is running as a background task with task id: c1/task-1\nTask Description: cargo test\n"
            })
            .to_string(),
            serde_json::json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "content": "Waiting for cargo test."
            })
            .to_string(),
        ];
        std::fs::write(&transcript, lines.join("\n") + "\n").unwrap();
        let agy_stop = serde_json::json!({
            "conversationId": "c1",
            "terminationReason": "NO_TOOL_CALL",
            "transcriptPath": transcript,
        });
        let sig = trim(
            agy_stop.to_string().as_bytes(),
            HookEngine::Antigravity,
            Some("Stop".into()),
        )
        .unwrap();
        assert_eq!(
            sig.last_assistant_message.as_deref(),
            Some("Waiting for cargo test.")
        );
        assert_eq!(
            sig.pending_tasks,
            Some(vec![AgentTask {
                id: "c1/task-1".into(),
                label: "cargo test".into(),
            }])
        );
    }
}
