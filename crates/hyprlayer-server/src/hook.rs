//! `hyprlayer-server hook <engine> [Event]`: a claude, codex, antigravity or opencode hook that reports one signal and gets out of the way.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use hyprlayer_core::antigravity::guard::{
    AgyGuardPolicy, AgyLeadGuardConfig, AgyStageGuard, GuardVerdict, LEAD_GUARD_WATCHDOG_SECS,
    command_line, denied_command, evaluate_non_shell_tool, is_lead_file_edit_tool,
    lead_guard_timeout_deny_json,
};
use hyprlayer_core::lead::LEAD_SCRATCH_ENV;
use hyprlayer_core::powershell::{self, Step, Verb};
use hyprlayer_core::process::Exec;
use hyprlayer_core::runtime::agent_control::truncate_last_reply;
use hyprlayer_core::shell::{
    self, Command, Item, Part, SHELLS, Script, Simple, Word, all_options, base_name, env_options,
    is_name, prefix_name, program_start, reads_script_from_stdin, shell_command, xargs_options,
};
use hyprlayer_core::tool_actions::{Call, Naming, classify_terminal};
use hyprlayer_models::{
    ActionCount, AgentSignal, AgentTask, ClaudeWorktreeAnswer, ClaudeWorktreeEvent, Harness,
    LeadWriteScope, PermissionDecision, PlanStep, TOOL_TARGET_CHARS,
};
use serde_json::Value;

use crate::client::RpcClient;

const FOLDERS_NAMED: usize = 5;
/// A slow or hung server must never stall the agent's turn.
const REPORT_BUDGET: Duration = Duration::from_millis(500);
// WHY: the opencode plugin reports beside its TUI and kills a hook after 5 s.
const PLUGIN_REPORT_BUDGET: Duration = Duration::from_secs(4);
/// Leaves 30 s of claude's 120 s `WorktreeCreate` timeout for the local fallback.
const CREATE_BUDGET: Duration = Duration::from_secs(90);
// WHY: above the server's hold limit and below claude's own hook timeout.
const HOLD_BUDGET: Duration = Duration::from_secs(595);
const PROMPT_BYTES: usize = 2 * 1024;
/// The server keeps a reply whole for `wait_agent` and cuts its own copy for lists and desktops.
const HOOK_REPLY_BYTES: usize = 1024 * 1024;
/// A longer plan is no checklist: the hook leaves the agent's last plan as it was.
const MAX_PLAN_STEPS: usize = 100;
const PLAN_STEP_CHARS: usize = 200;
const QUESTION_CHARS: usize = 200;
/// claude's answer that skips its "Switch model?" dialog.
const ALLOW_SWITCH: &str =
    r#"{"hookSpecificOutput":{"hookEventName":"PreModelSwitch","permissionDecision":"allow"}}"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadGuardMode {
    Claude,
    Codex,
    Antigravity,
}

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

fn action(name: &str, input: Option<&Value>, harness: Option<Harness>) -> Option<ActionCount> {
    let naming = Naming {
        harness,
        ..Default::default()
    };
    match classify_terminal(name, input.and_then(Value::as_object), naming) {
        Call::Action(action) => Some(action),
        Call::Hidden | Call::Ask => None,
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
            return create_worktree(socket, token).await;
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
    let raw = read_stdin();
    let Some(signal) = raw.as_deref().and_then(|raw| trim(raw, engine, event)) else {
        ack();
        return 0;
    };
    if let Some(format) = decision_format(engine, &signal.event) {
        let input = raw
            .as_deref()
            .and_then(|raw| serde_json::from_slice::<Value>(raw).ok())
            .and_then(|payload| held_input(engine, &payload))
            .unwrap_or(Value::Null);
        let held = hold(PathBuf::from(socket), token, signal, input);
        if let Ok(Some(decision)) = tokio::time::timeout(HOLD_BUDGET, held).await {
            let _ = writeln!(std::io::stdout(), "{}", format(&decision));
        }
        ack();
        return 0;
    }
    let budget = match engine {
        HookEngine::Opencode => PLUGIN_REPORT_BUDGET,
        _ => REPORT_BUDGET,
    };
    let landed = tokio::time::timeout(budget, report(PathBuf::from(socket), token, signal))
        .await
        .unwrap_or(false);
    ack();
    // WHY: the opencode plugin resends an unlanded report: a lost turn end strands the agent working.
    match (engine, landed) {
        (HookEngine::Opencode, false) => 1,
        _ => 0,
    }
}

async fn report(socket: PathBuf, token: String, signal: AgentSignal) -> bool {
    let Ok(client) = RpcClient::connect_socket(&socket).await else {
        return false;
    };
    drop(client.take_events());
    client.report_agent_signal(token, signal).await.is_ok()
}

fn decision_format(engine: HookEngine, event: &str) -> Option<fn(&PermissionDecision) -> String> {
    match (engine, event) {
        (HookEngine::Claude, "PermissionRequest") => Some(claude_decision),
        (HookEngine::Opencode, "PermissionRequest") => Some(opencode_decision),
        _ => None,
    }
}

fn held_input(engine: HookEngine, payload: &Value) -> Option<Value> {
    match engine {
        HookEngine::Opencode => {
            let ask = payload.get("data")?;
            Some(serde_json::json!({
                "action": ask.get("action"),
                "resources": ask.get("resources"),
            }))
        }
        _ => payload.get("tool_input").cloned(),
    }
}

fn opencode_decision(decision: &PermissionDecision) -> String {
    match decision.allow {
        true => "once".into(),
        false => "reject".into(),
    }
}

fn claude_decision(decision: &PermissionDecision) -> String {
    let behavior = if decision.allow { "allow" } else { "deny" };
    let mut verdict = serde_json::json!({ "behavior": behavior });
    if let Some(message) = &decision.message {
        verdict["message"] = Value::String(message.clone());
    }
    serde_json::json!({ "hookSpecificOutput": {
        "hookEventName": "PermissionRequest",
        "decision": verdict,
    } })
    .to_string()
}

async fn hold(
    socket: PathBuf,
    token: String,
    signal: AgentSignal,
    input: Value,
) -> Option<PermissionDecision> {
    let client = RpcClient::connect_socket(&socket).await.ok()?;
    drop(client.take_events());
    client
        .hold_agent_permission(token, signal, input)
        .await
        .ok()
        .flatten()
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
        false => Err(
            hyprlayer_core::process::strip_msys_tmp_warning(&String::from_utf8_lossy(&out.stderr))
                .trim()
                .to_string(),
        ),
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
    if hyprlayer_core::worktree::take_out_links(top, path).is_err() {
        return;
    }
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
    // WHY: git prints `C:/...` on Windows; collecting the components gives the native separators.
    let top: PathBuf = Path::new(&git(cwd, &["rev-parse", "--show-toplevel"])?)
        .components()
        .collect();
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
    let question = (payload.get("tool_input"))
        .and_then(|input| input.pointer("/questions/0/question")?.as_str())
        .map(|asked| asked.chars().take(QUESTION_CHARS).collect());
    let tool_name = text("tool_name");
    let (task_started, task_stopped) = if engine == HookEngine::Claude && event == "PostToolUse" {
        claude_post_tool_tasks(tool_name.as_deref(), payload)
    } else {
        (None, None)
    };
    let plan = (engine == HookEngine::Codex && event == "PostToolUse")
        .then(|| codex_plan(tool_name.as_deref(), payload))
        .flatten();
    // WHY: a subagent's own calls name it, and the agent's summary counts only the agent's.
    let own_call = event == "PreToolUse" && !payload.contains_key("agent_id");
    let harness = match engine {
        HookEngine::Codex => Harness::Codex,
        _ => Harness::Claude,
    };
    let action = tool_name
        .as_deref()
        .filter(|_| own_call)
        .and_then(|name| action(name, payload.get("tool_input"), Some(harness)));
    let source = text("source").or_else(|| {
        (engine == HookEngine::Claude
            && event == "PermissionRequest"
            && payload.contains_key("agent_id"))
        .then(|| "subagent".to_string())
    });
    Some(AgentSignal {
        event,
        session_id: text("session_id"),
        source,
        reason: text("reason").or_else(failure),
        tool_name,
        tool_target,
        question,
        action,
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
            let action = raw_name
                .filter(|_| hook_event == "PreToolUse")
                .and_then(|name| action(name, args, None));
            Some(AgentSignal {
                event: hook_event,
                session_id,
                model,
                tool_name,
                tool_target,
                action,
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
        "hyprlayer.idle" => Some(signal("Stop")),
        _ if outside_run => None,
        "session.tool.called" | "session.tool.success" | "session.tool.failed" => {
            let (name, input) = opencode_tool(&report, data)?;
            let called = kind == "session.tool.called";
            let cwd = text(&report, "cwd");
            Some(AgentSignal {
                tool_target: opencode_tool_target(&input),
                action: called
                    .then(|| action(&name, Some(&input), Some(Harness::Opencode)))
                    .flatten(),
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
        Some(cwd) => under(Path::new(cwd), path)
            .map(|p| p.to_string_lossy().into_owned())
            .into_iter()
            .collect(),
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

    if let Some(path) = transcript_path.map(Path::new)
        && let Some(state) = transcript_stop_state(path)
    {
        return Some(state);
    }
    let home = std::env::home_dir()?;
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
            Some(cwd) => under(cwd, p).map(|p| p.to_string_lossy().into_owned()),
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
            Some(cwd) => under(cwd, p).map(|p| p.to_string_lossy().into_owned()),
            None => Path::new(p).is_absolute().then(|| p.to_string()),
        })
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

fn truncate(mut s: String, max_bytes: usize) -> String {
    if s.len() > max_bytes {
        s.truncate(s.floor_char_boundary(max_bytes));
    }
    s
}

const BRANCH_WRITES: [&str; 12] = [
    "-d", "-D", "-m", "-M", "-c", "-C", "-f", "--delete", "--move", "--copy", "--force", "-u",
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
// WHY: each swaps the config git reads or the binary it runs.
const GIT_SWAPS: [&str; 4] = ["HOME", "XDG_CONFIG_HOME", "PATH", "PREFIX"];
// WHY: git takes any unambiguous prefix of a long option, so these match by prefix.
const GIT_PROGRAM_OPTIONS: [&str; 14] = [
    "--output",
    "--output-directory",
    "--prefix",
    "--upload-pack",
    "--receive-pack",
    "--exec",
    "--exec-path",
    "--ext-diff",
    "--textconv",
    "--filters",
    "--open-files-in-pager",
    "--config-env",
    "--server-option",
    "--paginate",
];
// WHY: man starts the pagers, and `help.format` or `man.viewer` can pick each of the others.
const HELP_PROGRAMS: [&str; 6] = ["man", "info", "emacsclient", "kfmclient", "less", "pager"];
const SIGNATURE_PROGRAMS: [&str; 3] = ["gpg", "gpgsm", "ssh-keygen"];
// WHY: an older git compresses a `.tar.gz` with `gzip`, and `export-subst` can check a signature.
const ARCHIVE_PROGRAMS: [&str; 4] = ["gzip", "gpg", "gpgsm", "ssh-keygen"];
const GIT_CONFIG_PATHS: [&str; 2] = ["--file", "--blob"];
const DECLARES: [&str; 5] = ["export", "local", "declare", "readonly", "typeset"];
const PATCH_HEADERS: [&str; 4] = [
    "*** Add File: ",
    "*** Update File: ",
    "*** Delete File: ",
    "*** Move to: ",
];
/// Under claude's 5 s hook timeout.
const SCOPE_BUDGET: Duration = Duration::from_secs(3);
// WHY: a slow host misses 3 s, and codex blocks the call without a reason once its hook takes 5 s.
const CODEX_SCOPE_BUDGET: Duration = Duration::from_secs(4);
const UNREADABLE: &str = "The Lead's guard could not read this tool call, so it is refused.";
/// Stands for what a word's expansion can't know; a bash string never holds a NUL.
const UNKNOWN: char = '\0';
// WHY: marks the glob or brace character after it, which the shell expands to names it finds.
const WILD: char = '\u{1}';
// WHY: `find` runs its command on any path under the one before this mark.
const BELOW: char = '\u{2}';
// WHY: from the hook's start, whose own 5 s timeout would block the call without a reason.
const HOOK_BUDGET: Duration = Duration::from_secs(4);

/// `hyprlayer-server lead-guard <checkout> [--codex]`: the Lead's PreToolUse hook on claude, or on
/// codex with `--codex`. The Lead writes only in the workstream worktrees it owns and its scratch
/// folder: its file tools write nowhere else but claude's memory folder, and its shell may not
/// write the main checkout or another agent's worktree, nor change the project's shared `.git`
/// beyond its own branches. The guard reads the shell forms a model writes: git and file-writing
/// commands, redirects, substitutions and paths through symlinks. Code run by an interpreter
/// (`python -c`, `node -e`, `perl -e`) is not read, so the Lead's prompt rules that out.
pub async fn run_lead_guard(checkout: &str, mode: LeadGuardMode) -> i32 {
    if mode == LeadGuardMode::Antigravity {
        return run_antigravity_lead_guard(checkout).await;
    }
    let codex = mode == LeadGuardMode::Codex;
    let started = std::time::Instant::now();
    let env = |name: &str| std::env::var(name).ok();
    let checkout = Path::new(checkout);
    let raw = read_stdin().unwrap_or_default();
    // A call the strictest scope lets pass needs no round trip to the server.
    let reason = match Guard::new(checkout, None, started, false, &env).refusal(&raw, codex) {
        None => None,
        Some(_) => {
            let budget = match codex {
                true => CODEX_SCOPE_BUDGET,
                false => SCOPE_BUDGET,
            }
            .min(HOOK_BUDGET.saturating_sub(started.elapsed()));
            let scope = tokio::time::timeout(budget, crate::mcp::lead_write_scope())
                .await
                .ok()
                .flatten();
            Guard::new(checkout, scope.as_ref(), started, true, &env).refusal(&raw, codex)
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

async fn run_antigravity_lead_guard(config_path: &str) -> i32 {
    let timeout_deny = lead_guard_timeout_deny_json();
    // WHY: agy fails open on hook timeout, so the guard must emit deny and exit 0 well before the 300 s hook timeout.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(LEAD_GUARD_WATCHDOG_SECS));
        let mut out = std::io::stdout();
        let _ = out.write_all(timeout_deny.as_bytes());
        let _ = out.flush();
        std::process::exit(0);
    });
    let started = std::time::Instant::now();
    let config: AgyLeadGuardConfig = match std::fs::read_to_string(Path::new(config_path))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    {
        Some(config) => config,
        None => {
            return emit_agy_lead_guard(Some(
                "The Lead's guard could not read its configuration, so it refused this tool call.",
            ));
        }
    };
    let raw = read_stdin().unwrap_or_default();
    let Ok(payload) = serde_json::from_slice::<Value>(&raw) else {
        return emit_agy_lead_guard(Some(UNREADABLE));
    };
    let env = |name: &str| std::env::var(name).ok();
    let reason = match Guard::new(&config.checkout, None, started, false, &env)
        .with_protected(&config.protected_roots)
        .refusal_antigravity(&payload)
    {
        None => None,
        Some(_) => {
            let budget = SCOPE_BUDGET.min(HOOK_BUDGET.saturating_sub(started.elapsed()));
            let scope = tokio::time::timeout(budget, crate::mcp::lead_write_scope())
                .await
                .ok()
                .flatten();
            Guard::new(&config.checkout, scope.as_ref(), started, true, &env)
                .with_protected(&config.protected_roots)
                .refusal_antigravity(&payload)
        }
    };
    emit_agy_lead_guard(reason.as_deref())
}

fn emit_agy_lead_guard(reason: Option<&str>) -> i32 {
    let answer = match reason {
        None => serde_json::json!({ "decision": "allow" }),
        Some(reason) => serde_json::json!({ "decision": "deny", "reason": reason }),
    };
    let _ = writeln!(std::io::stdout(), "{answer}");
    0
}

pub fn check_antigravity_lead_ask(
    config: &AgyLeadGuardConfig,
    scope: Option<&LeadWriteScope>,
    tool_name: &str,
    args: Option<&Value>,
    cwd: &Path,
) -> Option<String> {
    let env = |name: &str| std::env::var(name).ok();
    let payload = serde_json::json!({
        "toolCall": {
            "name": tool_name,
            "args": args,
        },
        "cwd": cwd.to_string_lossy(),
    });
    Guard::new(
        &config.checkout,
        scope,
        std::time::Instant::now(),
        true,
        &env,
    )
    .with_protected(&config.protected_roots)
    .refusal_antigravity(&payload)
}

enum AgyToolCall<'a> {
    Allowed,
    InvokeSubagent {
        isolated: bool,
    },
    ManageTask {
        action: Option<&'a str>,
    },
    SendCommandInput,
    RunWorkflow,
    Swarm,
    RunCommand {
        persistent: bool,
        command: Option<&'a str>,
        cwd: Option<&'a str>,
    },
    FileEdit {
        paths: Vec<&'a str>,
    },
    Unknown(&'a str),
}

fn arg_value<'a>(args: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    let args = args?;
    keys.iter().find_map(|key| args.get(*key))
}

fn arg_str<'a>(args: Option<&'a Value>, keys: &[&str]) -> Option<&'a str> {
    arg_value(args, keys).and_then(Value::as_str)
}

impl<'a> AgyToolCall<'a> {
    fn parse(tool_name: &'a str, args: Option<&'a Value>) -> Self {
        if matches!(
            tool_name,
            "call_mcp_tool"
                | "list_resources"
                | "read_resource"
                | "read_file"
                | "view_file"
                | "view_file_outline"
                | "view_code_item"
                | "list_dir"
                | "find_by_name"
                | "grep_search"
                | "glob"
                | "search_web"
                | "read_url_content"
                | "ask_question"
                | "update_steps"
                | "send_message"
                | "manage_subagents"
                | "schedule"
                | "define_subagent"
        ) || tool_name.starts_with("mcp__")
        {
            return Self::Allowed;
        }
        match tool_name {
            "invoke_subagent" => {
                let isolated = match arg_value(args, &["Workspace", "workspace"]) {
                    None | Some(Value::Null) => false,
                    Some(Value::String(s)) => !s.is_empty() && s != "inherit",
                    Some(_) => true,
                };
                Self::InvokeSubagent { isolated }
            }
            "manage_task" => Self::ManageTask {
                action: arg_str(args, &["Action", "action"]),
            },
            "send_command_input" => Self::SendCommandInput,
            "run_workflow" => Self::RunWorkflow,
            "swarm" => Self::Swarm,
            "run_command" => {
                let persistent =
                    arg_value(args, &["RunPersistent", "runPersistent", "run_persistent"])
                        .and_then(Value::as_bool)
                        == Some(true)
                        || arg_str(
                            args,
                            &[
                                "RequestedTerminalID",
                                "requestedTerminalId",
                                "requested_terminal_id",
                            ],
                        )
                        .is_some_and(|id| !id.is_empty());
                Self::RunCommand {
                    persistent,
                    command: command_line(args),
                    cwd: arg_str(args, &["Cwd", "cwd"]).filter(|s| !s.is_empty()),
                }
            }
            name if is_lead_file_edit_tool(name) => {
                let paths = args
                    .map(|a| {
                        [
                            "Path",
                            "TargetFile",
                            "file_path",
                            "path",
                            "AbsolutePath",
                            "NotebookPath",
                            "notebook_path",
                        ]
                        .iter()
                        .filter_map(|key| a.get(*key)?.as_str())
                        .filter(|p| !p.is_empty())
                        .collect()
                    })
                    .unwrap_or_default();
                Self::FileEdit { paths }
            }
            other => Self::Unknown(other),
        }
    }
}

pub fn run_stage_guard(policy_path: &Path) -> i32 {
    let policy: AgyGuardPolicy = match std::fs::read_to_string(policy_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    {
        Some(policy) => policy,
        None => {
            return emit_stage_guard_verdict(&GuardVerdict::Deny(
                "Stage guard policy could not be read".into(),
            ));
        }
    };
    let payload: Value = match read_stdin().and_then(|raw| serde_json::from_slice(&raw).ok()) {
        Some(payload) => payload,
        None => {
            return emit_stage_guard_verdict(&GuardVerdict::Deny(
                "Stage guard could not read the hook payload".into(),
            ));
        }
    };
    let Some(tool_name) = payload
        .pointer("/toolCall/name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    else {
        return emit_stage_guard_verdict(&GuardVerdict::Deny(
            "Stage guard payload is missing toolCall.name".into(),
        ));
    };
    let args = payload.pointer("/toolCall/args");
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let verdict = if tool_name == "run_command" {
        match command_line(args) {
            Some(command) => stage_guard_command(&policy, command),
            None => GuardVerdict::Deny("Stage guard could not read the shell command".into()),
        }
    } else {
        evaluate_non_shell_tool(&policy, tool_name, args, &cwd)
    };
    emit_stage_guard_verdict(&verdict)
}

fn emit_stage_guard_verdict(verdict: &GuardVerdict) -> i32 {
    let response = match verdict {
        GuardVerdict::Allow => serde_json::json!({ "decision": "allow" }),
        GuardVerdict::Deny(reason) => {
            serde_json::json!({ "decision": "deny", "reason": reason })
        }
        GuardVerdict::ForceAsk(reason) => {
            serde_json::json!({ "decision": "force_ask", "reason": reason })
        }
    };
    let _ = writeln!(std::io::stdout(), "{response}");
    0
}

pub fn run_helper_guard(policy_path: &Path, codex: bool) -> i32 {
    use hyprlayer_core::agent_helpers::{
        HelperGuardPolicy, HelperGuardVerdict, evaluate_helper_guard_with_context,
    };
    use hyprlayer_models::PermissionMode;

    let policy: HelperGuardPolicy = match std::fs::read_to_string(policy_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    {
        Some(policy) => policy,
        None => {
            return emit_helper_guard_verdict(
                &HelperGuardVerdict::Deny("Helper guard policy could not be read".into()),
                codex,
            );
        }
    };
    let payload: Value = match read_stdin().and_then(|raw| serde_json::from_slice(&raw).ok()) {
        Some(payload) => payload,
        None => {
            return emit_helper_guard_verdict(
                &HelperGuardVerdict::Deny("Helper guard could not read the hook payload".into()),
                codex,
            );
        }
    };
    let Some(tool_name) = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    else {
        return emit_helper_guard_verdict(
            &HelperGuardVerdict::Deny("Helper guard payload is missing tool_name".into()),
            codex,
        );
    };
    let live_mode = payload
        .get("permission_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .and_then(PermissionMode::try_parse);
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let verdict = evaluate_helper_guard_with_context(
        &policy,
        tool_name,
        payload.get("tool_input"),
        live_mode,
        &cwd,
    );
    emit_helper_guard_verdict(&verdict, codex)
}

fn emit_helper_guard_verdict(
    verdict: &hyprlayer_core::agent_helpers::HelperGuardVerdict,
    codex: bool,
) -> i32 {
    use hyprlayer_core::agent_helpers::HelperGuardVerdict;

    let (decision, reason) = match verdict {
        HelperGuardVerdict::Allow if codex => {
            let _ = writeln!(std::io::stdout(), "{{}}");
            return 0;
        }
        HelperGuardVerdict::Allow => return 0,
        HelperGuardVerdict::Ask(_) if codex => (
            "deny",
            "This agent has rules, and Hyprlayer can't tell what this command runs. Write it plainly.",
        ),
        HelperGuardVerdict::Ask(reason) => ("ask", reason.as_str()),
        HelperGuardVerdict::Deny(reason) => ("deny", reason.as_str()),
    };
    let answer = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": decision,
            "permissionDecisionReason": reason,
        }
    });
    let _ = writeln!(std::io::stdout(), "{answer}");
    0
}

fn stage_guard_command(policy: &AgyGuardPolicy, command: &str) -> GuardVerdict {
    if let Some(reason) =
        hyprlayer_core::antigravity::guard::agent_tool_denied(policy, "run_command", None)
    {
        return GuardVerdict::Deny(reason);
    }
    if policy.stage_guard != AgyStageGuard::None {
        if let Some(reason) = denied_shell(policy, command) {
            return GuardVerdict::Deny(reason);
        }
        if let Some(verdict) = hyprlayer_core::agent_protections::evaluate_shell_rules(
            &policy.rules,
            command,
            policy
                .dont_ask
                .then_some(hyprlayer_models::PermissionMode::DontAsk),
        ) && let hyprlayer_core::agent_protections::RuleVerdict::Deny(reason) = verdict
        {
            return GuardVerdict::Deny(reason);
        }
        let reason = match policy.stage_guard {
            AgyStageGuard::Validate => {
                "Validate requires confirmation before running shell commands"
            }
            AgyStageGuard::Commit => "Commit requires confirmation before running shell commands",
            AgyStageGuard::None => unreachable!(),
        };
        return GuardVerdict::ForceAsk(reason.into());
    }
    if let Some(verdict) = hyprlayer_core::agent_protections::evaluate_shell_rules(
        &policy.rules,
        command,
        policy
            .dont_ask
            .then_some(hyprlayer_models::PermissionMode::DontAsk),
    ) {
        return match verdict {
            hyprlayer_core::agent_protections::RuleVerdict::Deny(reason) => {
                GuardVerdict::Deny(reason)
            }
            hyprlayer_core::agent_protections::RuleVerdict::Ask(reason) => {
                GuardVerdict::ForceAsk(reason)
            }
            hyprlayer_core::agent_protections::RuleVerdict::Allow => GuardVerdict::Allow,
        };
    }
    if policy.dont_ask {
        return GuardVerdict::ForceAsk(
            "dontAsk mode delegates permission evaluation to the driver".into(),
        );
    }
    GuardVerdict::Allow
}

pub fn denied_shell(policy: &AgyGuardPolicy, command: &str) -> Option<String> {
    shell::walk_commands(command, &mut |program, args| {
        denied_command(policy, program, args)
    })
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
    // WHY: `None` when git's config couldn't be read, so no write is safe.
    named: Option<Vec<PathBuf>>,
    writable: Vec<PathBuf>,
    memory_dir: Option<PathBuf>,
}

struct Guard<'a> {
    checkout: PathBuf,
    protected: Vec<PathBuf>,
    /// `None` before the scope is known, when every path counts as shared.
    roots: Option<Roots>,
    started: std::time::Instant,
    asked: bool,
    /// Folders where a write may name a file the guard can't know: scratch and the temp dirs.
    temp: Vec<PathBuf>,
    scratch: Vec<PathBuf>,
    personal: Vec<PathBuf>,
    own_gits: std::cell::OnceCell<Vec<OwnGit>>,
    slow_git: std::cell::RefCell<Option<PathBuf>>,
    planted_git: std::cell::OnceCell<Option<PathBuf>>,
    programs: std::cell::RefCell<HashMap<(String, PathBuf), Option<String>>>,
    children: std::cell::RefCell<HashMap<(String, PathBuf), Option<PathBuf>>>,
    trees: std::cell::RefCell<HashMap<PathBuf, Option<String>>>,
    dotfiles: std::cell::Cell<bool>,
    #[cfg(unix)]
    links: std::cell::RefCell<LinkSearch>,
    env: &'a Env,
}

#[cfg(unix)]
#[derive(Default)]
struct LinkSearch {
    pending: Option<Vec<PathBuf>>,
    linked: std::collections::HashSet<(u64, u64)>,
    out_of_time: bool,
}

struct OwnGit {
    program: PathBuf,
    // WHY: the user's wrapper that fails here, where it can't see its own folder, may still run for the Lead.
    optional: bool,
    path: std::ffi::OsString,
    configs: std::cell::RefCell<HashMap<PathBuf, GitRead<Config>>>,
    exec_path: std::cell::OnceCell<GitRead<String>>,
}

type Config = std::rc::Rc<[ConfigEntry]>;

#[derive(Clone)]
enum GitRead<T> {
    Ok(T),
    Failed,
    TimedOut,
}

impl OwnGit {
    fn config(&self, tree: &Path, env: &Env, remaining: Duration) -> GitRead<Config> {
        let mut configs = self.configs.borrow_mut();
        if self.optional {
            if configs
                .values()
                .any(|value| matches!(value, GitRead::TimedOut))
            {
                return GitRead::TimedOut;
            }
            // WHY: a wrapper that hung once would use up the hook's time on every tree.
            if configs
                .values()
                .any(|value| matches!(value, GitRead::Failed))
            {
                return GitRead::Failed;
            }
        }
        (configs.entry(tree.to_path_buf()))
            .or_insert_with(|| read_config(tree, self, env, remaining))
            .clone()
    }

    fn exec_path(&self, tree: &Path, remaining: Duration) -> GitRead<PathBuf> {
        let read = || match git_output(tree, self, &["--exec-path"], remaining) {
            GitRead::Ok(output) => GitRead::Ok(output.trim().to_string()),
            GitRead::Failed => GitRead::Failed,
            GitRead::TimedOut => GitRead::TimedOut,
        };
        match self.exec_path.get_or_init(read) {
            GitRead::Ok(dir) => GitRead::Ok(tree.join(dir)),
            GitRead::Failed => GitRead::Failed,
            GitRead::TimedOut => GitRead::TimedOut,
        }
    }
}

impl<'a> Guard<'a> {
    fn new(
        checkout: &Path,
        scope: Option<&LeadWriteScope>,
        started: std::time::Instant,
        asked: bool,
        env: &'a Env,
    ) -> Self {
        let checkout = resolve(checkout);
        let known = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
            paths
                .into_iter()
                .filter(|path| path.is_absolute())
                .map(|path| resolve(&path))
                .collect()
        };
        let personal: Vec<PathBuf> = known(personal_files(env));
        let scratch = scope
            .map(|scope| scope.scratch.clone())
            .into_iter()
            .chain(env(LEAD_SCRATCH_ENV).map(PathBuf::from))
            .collect();
        let temp = scope
            .map(|scope| scope.scratch.clone())
            .into_iter()
            .chain(
                [LEAD_SCRATCH_ENV, "TMPDIR", "TEMP", "TMP"]
                    .into_iter()
                    .filter_map(env)
                    .map(PathBuf::from),
            )
            .chain([PathBuf::from("/tmp")])
            .collect();
        let (temp, scratch): (Vec<PathBuf>, Vec<PathBuf>) = (known(temp), known(scratch));
        let roots = scope.map(|scope| {
            let writable = known(scope.writable.clone());
            let lead_dirs: Vec<&PathBuf> = writable.iter().chain(&scratch).chain(&temp).collect();
            // WHY: a program run from PATH is one the Lead could replace, unless PATH holds its own folders.
            let home = env("HOME").or_else(|| env("USERPROFILE"));
            let path_dirs = env("PATH")
                .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .map(|dir| {
                    resolve(&checkout.join(home_path(&dir.to_string_lossy(), home.as_deref())))
                })
                .filter(|dir| {
                    !lead_dirs
                        .iter()
                        .any(|own| own.starts_with(dir) || dir.starts_with(own))
                        && !checkout.starts_with(dir)
                });
            Roots {
                shared: known(scope.protected.clone())
                    .into_iter()
                    .chain([checkout.clone()])
                    .chain(personal.iter().cloned())
                    .chain(path_dirs)
                    .collect(),
                named: None,
                writable,
                memory_dir: known(vec![scope.memory_dir.clone()]).pop(),
            }
        });
        let mut guard = Guard {
            checkout,
            protected: Vec::new(),
            roots,
            temp,
            scratch,
            personal,
            started,
            asked,
            own_gits: Default::default(),
            slow_git: Default::default(),
            planted_git: Default::default(),
            programs: Default::default(),
            children: Default::default(),
            trees: Default::default(),
            dotfiles: Default::default(),
            #[cfg(unix)]
            links: Default::default(),
            env,
        };
        let named = guard
            .roots
            .as_ref()
            .and_then(|_| guard.configs(&guard.checkout))
            .map(|configs| {
                let files = (configs.iter())
                    .flat_map(|entries| config_named_files(entries, &guard.checkout, env));
                known(files.collect())
            });
        if let Some(roots) = guard.roots.as_mut() {
            roots.named = named;
        }
        guard
    }

    fn with_protected(mut self, protected: &[PathBuf]) -> Self {
        self.protected = protected
            .iter()
            .filter(|path| path.is_absolute())
            .map(|path| resolve(path))
            .collect();
        if let Some(roots) = self.roots.as_mut() {
            roots.shared.extend(self.protected.iter().cloned());
        }
        self
    }

    fn remaining(&self) -> Duration {
        HOOK_BUDGET.saturating_sub(self.started.elapsed())
    }

    fn note_slow_git(&self, program: &Path) {
        let mut slow = self.slow_git.borrow_mut();
        if slow.is_none() {
            *slow = Some(program.to_path_buf());
        }
    }

    fn unreadable_config(&self, subject: &str, tree: &Path) -> String {
        match self.slow_git.borrow().as_ref() {
            Some(path) => format!(
                "{subject} in `{}`, whose effective config `{}` ran out of time to return",
                tree.display(),
                path.display()
            ),
            None => format!(
                "{subject} in `{}`, whose effective config the guard couldn't read",
                tree.display()
            ),
        }
    }

    fn configs(&self, tree: &Path) -> Option<Vec<Config>> {
        let gits = Some(self.own_gits()).filter(|gits| !gits.is_empty())?;
        let mut out = Vec::with_capacity(gits.len());
        for git in gits {
            match git.config(tree, self.env, self.remaining()) {
                GitRead::Ok(config) => out.push(config),
                GitRead::Failed if git.optional => {}
                GitRead::TimedOut => {
                    self.note_slow_git(&git.program);
                    return None;
                }
                GitRead::Failed => return None,
            }
        }
        Some(out)
    }

    // WHY: a git that can't find its programs fails or loops, so none runs until the Lead's folders are known.
    fn own_gits(&self) -> &[OwnGit] {
        self.own_gits.get_or_init(|| match &self.roots {
            Some(_) => self.find_own_gits(),
            None => Vec::new(),
        })
    }

    fn find_own_gits(&self) -> Vec<OwnGit> {
        let at = self.working_dir();
        let dirs: Vec<PathBuf> = path_dirs(&at, self.env)
            .into_iter()
            .filter(|dir| *dir != at)
            // WHY: a wrapper's next git may be the one a Lead link leads to.
            .filter_map(|dir| match self.authored(&dir) {
                false => self.kept(&dir, &at).then_some(dir),
                true => Some(self.installed(&dir.join(GIT), &at)?.parent()?.to_path_buf()),
            })
            .filter(|dir| !git_files(std::slice::from_ref(dir)).any(|git| self.authored(&git)))
            .collect();
        let extensions: &[&str] = match cfg!(windows) {
            true => &[".com", ".exe", ".bat", ".cmd"],
            false => &[""],
        };
        let mut programs: Vec<PathBuf> = path_readings(&at, self.env)
            .iter()
            .flat_map(|dirs| {
                let mut found = files_in(dirs, "git", extensions)
                    // WHY: PowerShell stops at a `git.cmd` in an earlier folder, but skips an empty PATH entry.
                    .filter(|git| cfg!(unix) || !wrapper(git) || git.parent() != Some(&at))
                    .filter_map(|git| self.installed(&git, &at));
                let first = found.next();
                let real = first
                    .iter()
                    .any(|git| wrapper(git))
                    .then(|| found.find(|git| !wrapper(git)))
                    .flatten();
                first.into_iter().chain(real)
            })
            .collect();
        programs.sort();
        programs.dedup();
        let real = programs.iter().any(|git| !wrapper(git));
        programs
            .into_iter()
            .filter_map(|program| {
                Some(OwnGit {
                    optional: real && wrapper(&program) && !program.starts_with(&self.checkout),
                    path: path_without(&program, &dirs)?,
                    program,
                    configs: Default::default(),
                    exec_path: Default::default(),
                })
            })
            .collect()
    }

    // WHY: a tool behind many names acts on the one it's run by, so a link runs as found unless it's the Lead's.
    fn installed(&self, found: &Path, at: &Path) -> Option<PathBuf> {
        let name = |path: &Path| base_name(&path.to_string_lossy());
        let (folder, target) = (found.parent()?, resolve(found));
        let dir = resolve(folder);
        match (self.authored(&target), self.authored(&dir)) {
            (true, _) => None,
            (false, false) => (self.kept(folder, at) && !self.linked(folder))
                .then_some(dir.join(found.file_name()?)),
            (false, true) => {
                let next = dir.join(std::fs::read_link(found).ok()?);
                (name(&target) == name(found) && self.guarded(next.parent()?)).then_some(target)
            }
        }
    }

    fn linked(&self, dir: &Path) -> bool {
        let link = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| is_link(&m));
        (dir.ancestors().zip(dir.ancestors().skip(1)))
            .any(|(path, parent)| link(path) && self.authored(parent))
    }

    // WHY: the Lead's shell writes anywhere but the shared folders, which hold each full PATH entry.
    fn kept(&self, dir: &Path, at: &Path) -> bool {
        !dir.starts_with(at) || self.guarded(dir)
    }

    fn guarded(&self, path: &Path) -> bool {
        let path = resolve(path);
        (self.roots.iter().flat_map(|roots| &roots.shared)).any(|root| path.starts_with(root))
    }

    fn working_dir(&self) -> PathBuf {
        std::env::current_dir().unwrap_or_else(|_| self.checkout.clone())
    }

    // WHY: with no `git.exe` on PATH, a trusted `git.cmd` could run any git there by name.
    fn planted_git(&self) -> Option<PathBuf> {
        let at = self.working_dir();
        // WHY: a git behind a Lead link, or beside a session outside the shared folders, may be the Lead's too.
        let planted = |git: &PathBuf| {
            self.authored(git) || (self.roots.is_some() && self.installed(git, &at).is_none())
        };
        path_readings(&at, self.env).iter().find_map(|dirs| {
            match files_in(dirs, GIT, &[""]).next() {
                Some(git) => Some(git).filter(planted),
                None => git_files(dirs).find(planted),
            }
        })
    }

    fn authored(&self, path: &Path) -> bool {
        let path = resolve(path);
        let within = |roots: &[PathBuf]| roots.iter().any(|root| path.starts_with(root));
        match &self.roots {
            None => !path.starts_with(&self.checkout) && !within(&self.personal),
            Some(roots) => {
                !within(&roots.shared)
                    && (within(&roots.writable) || within(&self.scratch) || within(&self.temp))
            }
        }
    }

    // WHY: with the scope asked for and not loaded, an installed program may still run, as nothing says it's the Lead's.
    fn planted(&self, path: &Path) -> bool {
        let known = |path: &Path| {
            let path = resolve(path);
            (self.scratch.iter().chain(&self.temp)).any(|root| path.starts_with(root))
        };
        self.authored(path) && (self.roots.is_some() || !self.asked || known(path))
    }

    // WHY: a `gh` the Lead links to a shell runs whatever its arguments name.
    fn planted_or_linked(&self, path: &Path) -> bool {
        let name = |path: &Path| base_name(&path.to_string_lossy());
        self.planted(path)
            || (name(path) != name(&resolve(path))
                && path.parent().is_some_and(|dir| self.planted(dir)))
    }

    fn program_refused(&self, name: &str, at: &Path) -> Option<String> {
        if name.contains(['/', '\\']) {
            return None;
        }
        let key = (name.to_string(), at.to_path_buf());
        if let Some(known) = self.programs.borrow().get(&key) {
            return known.clone();
        }
        let vital = matches!(base_name(name).as_str(), "git" | "gh" | "ssh");
        let (on_path, by_shell) = shell_matches(name, at, vital, self.env);
        let refused = self.shadowed(name, &on_path).or_else(|| {
            self.planted_program(vital, &by_shell).map(|file| {
                format!(
                    "`{name}`, which a shell can find at `{}`, a file you can write",
                    file.display()
                )
            })
        });
        self.programs.borrow_mut().insert(key, refused.clone());
        refused
    }

    // WHY: a Lead file earlier on PATH would stand in for a program the guard trusts.
    fn shadowed(&self, name: &str, on_path: &[PathBuf]) -> Option<String> {
        match on_path {
            // WHY: with no scope, `env` with a second copy on PATH would be refused before every command.
            [first, _, ..]
                if self.planted(first) || (self.authored(first) && prefix_name(name).is_none()) =>
            {
                Some(format!(
                    "`{name}`, which PATH finds first at `{}`, a file you can write",
                    resolve(first).display()
                ))
            }
            _ => None,
        }
    }

    fn planted_program(&self, vital: bool, found: &[Vec<PathBuf>]) -> Option<PathBuf> {
        let firsts = found.iter().filter_map(|shell| shell.first());
        firsts
            .filter(|first| vital || found.iter().flatten().any(|other| other != *first))
            .find(|first| match vital {
                true => self.planted_or_linked(first),
                false => self.planted(first),
            })
            .cloned()
    }

    fn git_config_refused(&self, tree: &Path) -> Option<String> {
        let known = self.trees.borrow().get(tree).cloned();
        known.unwrap_or_else(|| {
            let refused = self.read_git_config_refused(tree);
            (self.trees.borrow_mut()).insert(tree.to_path_buf(), refused.clone());
            refused
        })
    }

    // WHY: git reads global, system and included config the guard can't find itself, so it asks git.
    fn read_git_config_refused(&self, tree: &Path) -> Option<String> {
        if let Some(git) = self.planted_git.get_or_init(|| self.planted_git()) {
            return Some(match self.roots {
                Some(_) => format!(
                    "git, which PATH finds at `{}`, a file you can write",
                    git.display()
                ),
                None => "git".into(),
            });
        }
        let Some(configs) = self.configs(tree) else {
            return Some(self.unreadable_config("git", tree));
        };
        configs
            .iter()
            .flat_map(|entries| entries.iter())
            .find_map(|entry| {
                let origin = (entry.origin.as_ref())
                    .filter(|file| self.authored(file))
                    .map(|file| {
                        format!(
                            "git, which reads `{}` from `{}`, a file you can write",
                            entry.key,
                            file.display()
                        )
                    });
                origin.or_else(|| {
                    config_paths(entry, tree, self.env)
                        .into_iter()
                        .find(|program| self.authored(program))
                        .map(|program| {
                            format!(
                                "git, whose `{}` names `{}`, a file you can write",
                                entry.key,
                                program.display()
                            )
                        })
                })
            })
    }

    fn git_child_refused(&self, tree: &Path, sub: &str, args: &[String]) -> Option<String> {
        let home = (self.env)("HOME").or_else(|| (self.env)("USERPROFILE"));
        let planted = |files: Vec<PathBuf>| files.into_iter().find(|f| self.planted_or_linked(f));
        for git in self.own_gits() {
            let entries = match git.config(tree, self.env, self.remaining()) {
                GitRead::Ok(entries) => entries,
                GitRead::Failed if git.optional => continue,
                GitRead::TimedOut => {
                    self.note_slow_git(&git.program);
                    return Some(self.unreadable_config(&format!("`git {sub}`"), tree));
                }
                GitRead::Failed => {
                    return Some(self.unreadable_config(&format!("`git {sub}`"), tree));
                }
            };
            for program in git_child_commands(self, tree, sub, args, &entries) {
                let found = if program.contains(['/', '\\']) {
                    planted(vec![tree.join(home_path(&program, home.as_deref()))])
                } else {
                    let look = || {
                        let shells = shell_matches(&program, tree, false, self.env).1;
                        planted(
                            shells
                                .into_iter()
                                .filter_map(|s| s.into_iter().next())
                                .collect(),
                        )
                    };
                    let on_path = (self.children.borrow_mut())
                        .entry((program.clone(), tree.to_path_buf()))
                        .or_insert_with(look)
                        .clone();
                    if on_path.is_none() && (self.env)("GIT_EXEC_PATH").is_none() {
                        continue;
                    }
                    // WHY: git prepends its exec path to PATH before starting a helper.
                    let exec_dir = match git.exec_path(tree, self.remaining()) {
                        GitRead::Ok(dir) => Some(dir),
                        GitRead::Failed => (self.env)("GIT_EXEC_PATH").map(|dir| tree.join(dir)),
                        GitRead::TimedOut => {
                            self.note_slow_git(&git.program);
                            return Some(format!(
                                "`git {sub}`, whose exec path `{}` ran out of time to return",
                                git.program.display()
                            ));
                        }
                    };
                    let own = exec_dir.and_then(|dir| {
                        files_in(std::slice::from_ref(&dir), &program, &["", ".exe"]).next()
                    });
                    match own {
                        Some(own) => planted(vec![own]),
                        None => on_path,
                    }
                };
                if let Some(file) = found {
                    return Some(format!(
                        "`git {sub}`, which can run `{}`, a file you can write",
                        file.display()
                    ));
                }
            }
        }
        None
    }

    // WHY: a push runs the hooks of the repo it lands in, and a name that is no remote is a folder.
    fn push_target_refused(&self, tree: &Path, remote: &str) -> Option<String> {
        let home = (self.env)("HOME").or_else(|| (self.env)("USERPROFILE"));
        let Some(configs) = self.configs(tree) else {
            return Some(self.unreadable_config(&format!("`git push {remote}`"), tree));
        };
        let named = format!("remote.{remote}.");
        let known = (configs.iter().flat_map(|entries| entries.iter()))
            .any(|entry| entry.key.starts_with(&named));
        (configs.iter())
            .flat_map(|entries| git_transports(remote, true, entries))
            .filter_map(|transport| match transport {
                GitTransport::Local(repo) => Some(tree.join(home_path(&repo, home.as_deref()))),
                _ => None,
            })
            .find(|repo| {
                let suffixed = PathBuf::from(format!("{}.git", repo.display()));
                [repo.join(".git"), suffixed]
                    .iter()
                    .any(|repo| self.authored(repo))
            })
            .map(|repo| match known {
                true => format!(
                    "`git push {remote}`, which runs the hooks of the repo at `{}`, a folder you can write",
                    repo.display()
                ),
                false => format!(
                    "`git push {remote}`: `{remote}` is no configured remote, so git takes it as the \
folder `{}`, which you can write",
                    repo.display()
                ),
            })
    }

    // WHY: git hands these to a shell, which expands them and may run more than the first word.
    fn shell_programs(&self, command: &str, at: &Path) -> Vec<String> {
        let own = (self.env)("USER").map(|user| format!("~{user}/"));
        let command = own.map_or_else(|| command.into(), |own| command.replace(&own, "~/"));
        self.script_programs(&shell::parse(&command), at)
    }

    fn script_programs(&self, script: &Script, at: &Path) -> Vec<String> {
        let walk = Walk::new(self, at);
        (script.0.iter())
            .flat_map(|item| match &item.command {
                Command::Subshell(inner) => self.script_programs(inner, at),
                Command::Simple(simple) => {
                    let words: Vec<String> = (simple.words.iter())
                        .map(|word| walk.expand(word).replace(WILD, ""))
                        .collect();
                    let start = program_start(&words);
                    let prefixes = words[..start].iter().filter(|word| starts_program(word));
                    let programs = prefixes.chain(words.get(start)).cloned();
                    let shell = (words.get(start))
                        .filter(|program| SHELLS.contains(&base_name(program).as_str()))
                        .map(|_| self.shell_file_programs(&words[start + 1..], at));
                    let programs = programs.chain(shell.into_iter().flatten());
                    let inner = (simple.words.iter().flat_map(Word::subs))
                        .flat_map(|sub| [self.script_programs(sub, at), self.script_paths(sub, at)])
                        .flatten();
                    programs.chain(inner).collect()
                }
            })
            // WHY: a name with an unknown end still tells which folder it's in.
            .filter_map(|program| match program.split_once(UNKNOWN) {
                Some((known, _)) => Some(known.to_string()).filter(|k| k.contains(['/', '\\'])),
                None => Some(program),
            })
            .collect()
    }

    fn shell_file_programs(&self, args: &[String], at: &Path) -> Vec<String> {
        match shell_command(args) {
            Some(command) => self.script_programs(&shell::parse(command), at),
            None => (args.iter().find(|arg| !arg.starts_with('-')))
                .map(|file| match file.contains(['/', '\\']) {
                    true => file.clone(),
                    false => format!("./{file}"),
                })
                .into_iter()
                .collect(),
        }
    }

    // WHY: a substitution may print the program, so each path it names could be one.
    fn script_paths(&self, script: &Script, at: &Path) -> Vec<String> {
        let walk = Walk::new(self, at);
        (script.0.iter())
            .flat_map(|item| match &item.command {
                Command::Subshell(inner) => self.script_paths(inner, at),
                Command::Simple(simple) => (simple.words.iter())
                    .map(|word| walk.expand(word).replace(WILD, ""))
                    .filter(|word| word.contains(['/', '\\']))
                    .collect(),
            })
            .collect()
    }

    fn place(&self, path: &Path) -> Place {
        let Some(roots) = &self.roots else {
            return Place::Shared;
        };
        let path = resolve(path);
        if self.protected.iter().any(|root| path.starts_with(root)) {
            return Place::Shared;
        }
        let Some(named) = &roots.named else {
            return Place::Shared;
        };
        if (roots.shared.iter())
            .chain(named)
            .any(|root| path.starts_with(root))
        {
            return Place::Shared;
        }
        roots
            .writable
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
            .map_or_else(
                // WHY: a share or device path can reach the checkout under a name no root has.
                || match remote(&path) {
                    true => Place::Shared,
                    false => Place::Outside,
                },
                |inside| match inside.components().any(|part| part.as_os_str() == ".git") {
                    true => Place::OwnedGit,
                    false => Place::Owned,
                },
            )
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
        self.change_refused(at, target, true)
    }

    fn change_refused(&self, at: &Path, target: &str, links: bool) -> bool {
        if let Some((top, _)) = target.split_once(BELOW) {
            return self.change_refused(at, top, false) || self.holds_shared(at, top);
        }
        let msys = msys_path(target);
        self.one_write_refused(at, target, links)
            || (msys != target && self.one_write_refused(at, &msys, links))
    }

    fn holds_shared(&self, at: &Path, folder: &str) -> bool {
        let Some(roots) = &self.roots else {
            return true;
        };
        let Some(named) = &roots.named else {
            return true;
        };
        let tops: Vec<PathBuf> = [folder, &msys_path(folder)]
            .into_iter()
            .filter_map(|folder| under(at, folder))
            .map(|top| resolve(&top))
            .collect();
        (roots.shared.iter().chain(named)).any(|root| tops.iter().any(|top| root.starts_with(top)))
    }

    fn one_write_refused(&self, at: &Path, target: &str, links: bool) -> bool {
        let Some(split) = target.find([UNKNOWN, WILD]) else {
            return under(at, target).is_none_or(|path| {
                (!resolve(&path).starts_with("/dev") && self.place(&path) <= Place::OwnedGit)
                    || (links && self.hard_linked_into_shared(&path))
            });
        };
        let (known, tail) = target.split_at(split);
        let unknown = tail.contains(UNKNOWN);
        let component = known.rfind(is_separator).map_or(0, |end| end + 1);
        let dir = match known.rfind(is_separator) {
            Some(end) => under(at, &known[..=end]),
            None => (!unknown).then(|| at.to_path_buf()),
        };
        dir.map(|dir| resolve(&dir))
            .is_none_or(|dir| match unknown {
                true => {
                    tail.contains("..")
                        || !self.temp.iter().any(|t| dir.starts_with(t))
                        || self.place(&dir) <= Place::OwnedGit
                }
                false => self.glob_refused(&dir, &target[component..], links),
            })
    }

    fn glob_refused(&self, dir: &Path, pattern: &str, links: bool) -> bool {
        let dotfiles = self.dotfiles.get();
        let parts: Vec<&str> = pattern
            .split(is_separator)
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        let Some(roots) = &self.roots else {
            return true;
        };
        let guarded = (roots.shared.iter().cloned())
            .chain(roots.writable.iter().map(|root| root.join(".git")));
        parts.contains(&"..")
            || self.place(dir) <= Place::OwnedGit
            || self.matches_refused(dir, &parts, links)
            || guarded
                .filter_map(|root| root.strip_prefix(dir).ok().map(Path::to_path_buf))
                .any(|inside| {
                    inside.components().zip(&parts).all(|(name, part)| {
                        glob_matches(part, &name.as_os_str().to_string_lossy(), dotfiles)
                    })
                })
    }

    fn matches_refused(&self, dir: &Path, parts: &[&str], links: bool) -> bool {
        let mut seen = 0;
        let mut current = vec![dir.to_path_buf()];
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let mut next = Vec::new();
            for entry in current
                .iter()
                .filter_map(|d| std::fs::read_dir(d).ok())
                .flatten()
                .flatten()
            {
                seen += 1;
                if seen > TREE_LIMIT {
                    return true;
                }
                let name = entry.file_name();
                if !glob_matches(part, &name.to_string_lossy(), self.dotfiles.get()) {
                    continue;
                }
                let path = entry.path();
                let link = std::fs::symlink_metadata(&path).is_ok_and(|m| is_link(&m));
                if (link && !last)
                    || (last
                        && (self.place(&path) <= Place::OwnedGit
                            || (links && self.hard_linked_into_shared(&path))))
                {
                    return true;
                }
                if path.is_dir() {
                    next.push(path);
                }
            }
            current = next;
        }
        false
    }

    fn steps_refused(&self, dir: &Path, steps: &[Step]) -> Option<String> {
        steps.iter().find_map(|step| match step {
            Step::Native(words) => self.native_refused(dir, words),
            Step::Script(path) => self.script_refused(dir, path),
            Step::Write(write) => self.ps_write_refused(dir, write),
        })
    }

    fn native_refused(&self, dir: &Path, words: &[String]) -> Option<String> {
        let (program, args) = words.split_first()?;
        let extra = match program.as_str() {
            "gh" => gh_refused(args),
            "rg" => args
                .iter()
                .find(|a| a.starts_with("--pre") || a.starts_with("--hostname-bin"))
                .map(|a| format!("`rg {a}`, which runs another program")),
            "cargo" => self.cargo_refused(dir, args),
            _ => None,
        };
        extra.or_else(|| Walk::new(self, dir).simple(&literals(words), false))
    }

    fn cargo_refused(&self, dir: &Path, args: &[String]) -> Option<String> {
        let instead = "run builds and tests through `run_script` or in a workstream";
        let sub = args.iter().find(|a| !a.starts_with('-'));
        let allowed = match sub.map(String::as_str) {
            None => args.iter().all(|a| a == "--version" || a == "-V"),
            Some("metadata" | "tree") => true,
            Some("fmt") => args.iter().any(|a| a == "--check"),
            _ => false,
        };
        let options = args.iter().any(|a| {
            a == "--" || a.starts_with("--config") || a.starts_with("-Z") || a.starts_with('+')
        });
        if !allowed || options {
            return Some(format!(
                "`cargo {}`: the guard allows only `cargo metadata`, `cargo tree`, `cargo --version` \
and `cargo fmt --check`, without --config, -Z or a toolchain, so {instead}",
                args.join(" ")
            ));
        }
        let manifests: Vec<PathBuf> = flag_values(args, &[], &["--manifest-path"])
            .into_iter()
            .map(|m| under(dir, m).map(|m| resolve(&m)))
            .collect::<Option<_>>()?;
        let checkout = resolve(&self.checkout);
        if let Some(m) = manifests
            .iter()
            .find(|m| !m.starts_with(&checkout) && self.place(m) != Place::Owned)
        {
            return Some(format!(
                "`--manifest-path {}`, outside the main checkout and your own worktree",
                m.display()
            ));
        }
        std::iter::once(resolve(dir))
            .chain(manifests.iter().filter_map(|m| m.parent().map(Path::to_path_buf)))
            .flat_map(|base| base.ancestors().map(Path::to_path_buf).collect::<Vec<_>>())
            .filter(|anc| {
                // WHY: before the scope is known any folder outside the checkout may be the Lead's.
                let writable = match self.roots {
                    None => !anc.starts_with(&checkout),
                    Some(_) => {
                        matches!(self.place(anc), Place::Owned | Place::OwnedGit)
                            || self.scratch.iter().any(|root| anc.starts_with(root))
                    }
                };
                writable
                    && [
                        [".cargo", "config"],
                        [".cargo", "config.toml"],
                        ["rust-toolchain", ""],
                        ["rust-toolchain.toml", ""],
                    ]
                    .iter()
                    .map(|parts| {
                        (parts.iter())
                            .filter(|part| !part.is_empty())
                            .fold(anc.clone(), |at, part| at.join(part))
                    })
                    .any(|file| file.exists() && !self.as_in_checkout(&file))
            })
            .map(|anc| {
                format!(
                    "a cargo or toolchain config in `{}`, which can name a program to run: {instead}",
                    anc.display()
                )
            })
            .next()
    }

    fn as_in_checkout(&self, file: &Path) -> bool {
        let file = resolve(file);
        let twin = (self.roots.iter())
            .flat_map(|r| r.writable.iter())
            .find_map(|tree| file.strip_prefix(tree).ok())
            .map(|inside| self.checkout.join(inside));
        twin.and_then(|twin| std::fs::read(twin).ok())
            .zip(std::fs::read(&file).ok())
            .is_some_and(|(theirs, mine)| theirs == mine)
    }

    fn script_refused(&self, dir: &Path, path: &str) -> Option<String> {
        let scripts = resolve(&self.checkout.join("scripts"));
        under(dir, path)
            .map(|p| resolve(&p))
            .filter(|p| p.starts_with(&scripts) && p.is_file())
            .is_none()
            .then(|| format!("`{path}`: only the main checkout's own `scripts` run, by full path"))
    }

    fn ps_write_refused(&self, dir: &Path, write: &powershell::Write) -> Option<String> {
        let created = |target: &str, source: Option<&str>| {
            let name = match (Path::new(target).is_dir(), source) {
                (true, Some(source)) => source,
                _ => target,
            };
            runnable(name, self.env).then(|| {
                format!(
                    "`{target}`, a program cmd could run from its folder: use another extension"
                )
            })
        };
        let path = write.path.as_str();
        let destination = write.destination.as_deref().unwrap_or("");
        match write.verb {
            Verb::SetContent | Verb::AddContent => self
                .ps_target_refused(dir, path)
                .or_else(|| created(path, None)),
            Verb::NewItem => self
                .ps_target_refused(dir, path)
                .or_else(|| (!write.directory).then(|| created(path, None)).flatten()),
            Verb::Remove => self
                .ps_target_refused(dir, path)
                .or_else(|| tree_refused(path, |_| false)),
            Verb::Copy | Verb::Move => {
                let file = into_folder(destination, path);
                self.source_refused(path, write.verb == Verb::Move)
                    .or_else(|| self.ps_target_refused(dir, &file))
                    .or_else(|| created(&file, None))
            }
        }
    }

    fn source_refused(&self, raw: &str, moved: bool) -> Option<String> {
        let path = PathBuf::from(raw.replace('/', "\\"));
        let plain = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && !is_link(&m))
            && !self.hard_linked_into_shared(&path);
        let in_git = under_git(raw) || under_git(&resolve(&path).to_string_lossy());
        match (
            plain && full_drive_path(raw) && !in_git && !short_name(raw),
            moved,
        ) {
            (false, _) => Some(format!(
                "copying or moving `{raw}`: the source must be a plain file (no folder, link or \
hard link, nothing in `.git`) named by its full path"
            )),
            (true, true) => self.ps_target_refused(Path::new(""), raw),
            (true, false) => None,
        }
    }

    fn ps_target_refused(&self, _dir: &Path, raw: &str) -> Option<String> {
        let path = raw.replace('/', "\\");
        if !full_drive_path(&path) {
            return Some(format!(
                "a write to `{raw}`, which isn't a full drive path: write `C:\\...` in full"
            ));
        }
        if under_git(&path) {
            return Some(format!("a write to `{raw}`, in a `.git`"));
        }
        if path[2..].contains(':') {
            return Some(format!(
                "a write to `{raw}`, which names a stream or provider"
            ));
        }
        let odd = path[3..]
            .split('\\')
            .any(|part| part == "." || part == ".." || part.ends_with(['.', ' ']));
        if odd {
            return Some(format!(
                "a write to `{raw}`: name each folder plainly, without `.`, `..` or a trailing dot \
or space"
            ));
        }
        if short_name(&path) {
            return Some(format!(
                "a write to `{raw}`: name each folder by its long name, not an 8.3 short name"
            ));
        }
        let literal = PathBuf::from(&path);
        let resolved = resolve(&literal);
        if under_git(&resolved.to_string_lossy()) {
            return Some(format!("a write to `{raw}`, in a `.git`"));
        }
        let inside = self.place(&resolved) == Place::Owned
            || self.scratch.iter().any(|root| resolved.starts_with(root));
        if !inside {
            return Some(format!(
                "a write to `{raw}`, outside the Lead's own worktrees and scratch"
            ));
        }
        let linked = literal
            .ancestors()
            .filter_map(|a| std::fs::symlink_metadata(a).ok())
            .any(|m| is_link(&m));
        if linked || self.hard_linked_into_shared(&resolved) {
            return Some(format!(
                "a write to `{raw}`, which passes through a link, junction or hard link"
            ));
        }
        None
    }

    fn known_trees(&self) -> Vec<PathBuf> {
        let roots = (self.roots.iter()).flat_map(|r| r.shared.iter().chain(&r.writable).cloned());
        std::iter::once(self.checkout.clone())
            .chain(roots)
            .collect()
    }

    fn common_git_dir(&self) -> Option<PathBuf> {
        let dotgit = self.checkout.join(".git");
        let meta = std::fs::symlink_metadata(&dotgit).ok()?;
        match (meta.is_dir() && !is_link(&meta), meta.is_file()) {
            (true, _) => Some(resolve(&dotgit)),
            (false, true) => {
                let own = gitfile_target(&self.checkout)?;
                let common = std::fs::read_to_string(own.join("commondir")).ok()?;
                Some(resolve(&own.join(common.trim())))
            }
            _ => None,
        }
    }

    // WHY: git finds its repo at the first `.git` or bare layout above `dir`, so a planted one wins.
    fn git_repo(&self, dir: &Path) -> Result<PathBuf, String> {
        let unknown = |what: String| {
            Err(format!(
                "{what}: git runs only in the main checkout and the project's worktrees"
            ))
        };
        let found = dir.ancestors().find_map(|at| {
            let layout = at.join("HEAD").is_file()
                && (at.join("commondir").is_file()
                    || (at.join("objects").is_dir() && at.join("refs").is_dir()));
            match std::fs::symlink_metadata(at.join(".git")) {
                Ok(meta) => Some((at.to_path_buf(), Some(meta))),
                Err(_) => layout.then(|| (at.to_path_buf(), None)),
            }
        });
        let Some((tree, meta)) = found else {
            return unknown(format!("git in `{}`, which is in no repo", dir.display()));
        };
        let Some(meta) = meta else {
            return unknown(format!("a git folder at `{}`", tree.display()));
        };
        if !self.known_trees().contains(&tree) {
            return unknown(format!(
                "a repo at `{}` the guard doesn't know",
                tree.display()
            ));
        }
        let Some(common) = self.common_git_dir() else {
            return unknown("a main checkout with no readable `.git`".into());
        };
        let git_dir = match (tree == self.checkout, meta.is_file() && !is_link(&meta)) {
            (true, false) => Some(common.clone()),
            _ => gitfile_target(&tree).filter(|d| {
                d.starts_with(common.join("worktrees")) || (tree == self.checkout && d == &common)
            }),
        };
        let Some(git_dir) = git_dir else {
            return unknown(format!(
                "`{}`, whose `.git` doesn't lead into the main checkout's repo",
                tree.display()
            ));
        };
        [
            common.join("config"),
            common.join("config.worktree"),
            git_dir.join("config.worktree"),
        ]
        .into_iter()
        .filter_map(|file| std::fs::read_to_string(&file).ok().map(|text| (file, text)))
        .find_map(|(file, text)| {
            config_entries(&text)
                .into_iter()
                .find(|(key, value)| config_redirects(key, value))
                .map(|(key, _)| {
                    format!(
                        "git in a repo whose `{}` sets `{key}`, which points git at another tree \
or a program",
                        file.display()
                    )
                })
        })
        .map_or(Ok(tree), Err)
    }

    // WHY: a `remote.<name>.fetch` into `refs/heads/` makes a plain `git fetch` move shared branches.
    fn fetch_mapping_refused(&self, tree: &Path) -> Option<String> {
        let Some(configs) = self.configs(tree) else {
            return Some(self.unreadable_config("`git fetch`", tree));
        };
        configs
            .iter()
            .flat_map(|entries| entries.iter())
            .find(|e| {
                let refspec = e.value.trim_start_matches('+');
                let fetched = e.key.starts_with("remote.") && e.key.ends_with(".fetch");
                let into = refspec.split_once(':').map_or("", |(_, dst)| dst);
                let mirror = e.key.starts_with("remote.")
                    && e.key.ends_with(".mirror")
                    && !matches!(
                        e.value.to_ascii_lowercase().as_str(),
                        "false" | "no" | "off" | "0"
                    );
                mirror
                    || (fetched
                        && !refspec.starts_with('^')
                        && !into.is_empty()
                        && !into.starts_with("refs/remotes/")
                        && !into.starts_with("refs/tags/"))
            })
            .map(|e| {
                format!(
                    "`git fetch`, which `{} = {}` points outside `refs/remotes/`",
                    e.key, e.value
                )
            })
    }

    fn own_branches(&self) -> Vec<String> {
        let common = self.common_git_dir();
        (self.roots.iter())
            .flat_map(|r| r.writable.iter())
            .filter_map(|tree| gitfile_target(tree))
            .filter(|git_dir| {
                common
                    .as_ref()
                    .is_some_and(|c| git_dir.starts_with(c.join("worktrees")))
            })
            .filter_map(|git_dir| std::fs::read_to_string(git_dir.join("HEAD")).ok())
            .filter_map(|head| {
                head.trim()
                    .strip_prefix("ref: refs/heads/")
                    .map(str::to_string)
            })
            .collect()
    }

    fn push_refused(&self, rest: &[String], tree: Option<&Path>) -> Option<String> {
        let own = self.own_branches();
        let configs = tree.and_then(|tree| self.configs(tree));
        // WHY: `remote.<remote>.push`, or `push.default=upstream` with an upstream of another name, sends `git push <remote> <b>` elsewhere.
        let remapped = |remote: &str, src: &str| {
            let name = (src
                .strip_prefix("refs/heads/")
                .or_else(|| src.strip_prefix("heads/")))
            .unwrap_or(src);
            let remaps = |entries: &Config| {
                let value = |key: &str| entries.iter().rfind(|e| e.key == key).map(|e| &e.value);
                let to_upstream = value("push.default").is_some_and(|mode| {
                    matches!(mode.to_ascii_lowercase().as_str(), "upstream" | "tracking")
                });
                value(&format!("remote.{remote}.push")).is_some()
                    || (to_upstream
                        && value(&format!("branch.{name}.merge"))
                            .is_some_and(|merge| *merge != format!("refs/heads/{name}")))
            };
            configs
                .as_ref()
                .is_none_or(|configs| configs.iter().any(remaps))
        };
        let branch = |r: &str| {
            let name = r.strip_prefix("refs/heads/").unwrap_or(r);
            own.iter().any(|b| b == name).then_some(name.to_string())
        };
        let plain = rest.iter().filter(|a| a.starts_with('-')).all(|a| {
            matches!(
                a.as_str(),
                "-q" | "--quiet"
                    | "-u"
                    | "--set-upstream"
                    | "-n"
                    | "--dry-run"
                    | "-v"
                    | "--verbose"
                    | "--porcelain"
            )
        });
        let words: Vec<&str> = (rest.iter())
            .filter(|a| !a.starts_with('-'))
            .map(String::as_str)
            .collect();
        let pushed = words.split_first().is_some_and(|(remote, specs)| {
            remote_name(remote)
                && !specs.is_empty()
                && specs.iter().all(|spec| {
                    let (src, dst) = match spec.split_once(':') {
                        Some(pair) => pair,
                        None if remapped(remote, spec) => return false,
                        None => (*spec, *spec),
                    };
                    branch(src).is_some() && branch(src) == branch(dst)
                })
        });
        (!plain || !pushed).then(|| {
            "`git push`: the guard allows only `git push [-u] <remote> <your branch>`, pushing a \
branch your own worktree has checked out under the same name (as `<branch>:<branch>` when git's \
config maps a push elsewhere)"
                .to_string()
        })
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
                    && paths.iter().all(|path| {
                        under(&cwd, path).is_some_and(|path| self.may_edit(&path, false))
                    });
                (!allowed).then(|| "a patch".to_string())
            }
            "Edit" | "Write" | "NotebookEdit" => {
                let Some(path) = text("file_path").or_else(|| text("notebook_path")) else {
                    return Some(UNREADABLE.into());
                };
                (!under(&cwd, path).is_some_and(|path| self.may_edit(&path, true)))
                    .then(|| "a file edit".to_string())
            }
            "Bash" if codex && cfg!(windows) => {
                let Some(command) = text("command") else {
                    return Some(UNREADABLE.into());
                };
                match powershell::read(command) {
                    Err(why) => Some(why),
                    Ok(steps) => [&cwd, &self.checkout]
                        .into_iter()
                        .find_map(|dir| self.steps_refused(dir, &steps)),
                }
            }
            "Bash" => {
                let Some(command) = text("command") else {
                    return Some(UNREADABLE.into());
                };
                self.dotfiles.set(matches_dotfiles(command));
                let script = shell::parse(command);
                // codex may report a cwd other than the command's workdir.
                [Some(&cwd), codex.then_some(&self.checkout)]
                    .into_iter()
                    .flatten()
                    .find_map(|dir| {
                        let mut walk = Walk::new(self, dir);
                        walk.guessed = *dir != cwd;
                        walk.script(&script)
                    })
            }
            _ => None,
        };
        refused.map(|what| self.format_refusal(&what))
    }

    fn format_refusal(&self, what: &str) -> String {
        let unscoped = match &self.roots {
            None => std::borrow::Cow::Borrowed(
                " The guard couldn't load the Lead's write scope from the server in time, so \
it treated every folder as the main checkout: retry the call.",
            ),
            Some(Roots { named: None, .. }) => match self.slow_git.borrow().as_ref() {
                Some(path) => std::borrow::Cow::Owned(format!(
                    " The guard ran out of time reading git's config from `{}`, which can name \
files git runs, so it treated every folder as the main checkout.",
                    path.display()
                )),
                None => std::borrow::Cow::Borrowed(
                    " The guard couldn't read git's config, which can name files git runs, so it \
treated every folder as the main checkout.",
                ),
            },
            Some(_) => std::borrow::Cow::Borrowed(""),
        };
        let slow = match self.links_out_of_time() {
            true => {
                " The file has another hard link, and the guard ran out of time checking that \
it isn't in a folder that isn't yours: remove or replace the whole folder it's in, or work on a copy."
            }
            false => "",
        };
        let folders = self.folders();
        format!(
            "The Lead writes only in the workstream worktrees it owns and its scratch folder \
(`$HYPRLAYER_LEAD_SCRATCH`){folders}. Refused {what}.{unscoped}{slow}"
        )
    }

    fn names_protected_root(&self, command: &str) -> bool {
        let command = command.to_ascii_lowercase();
        self.protected
            .iter()
            .filter_map(|root| root.file_name()?.to_str())
            .filter(|name| !name.is_empty())
            .any(|name| command.contains(&name.to_ascii_lowercase()))
    }

    fn may_edit_artifact(&self, path: &Path, artifact_dir: Option<&Path>) -> bool {
        let Some(roots) = &self.roots else {
            return false;
        };
        let Some(named) = &roots.named else {
            return false;
        };
        let Some(dir) = artifact_dir.filter(|dir| dir.is_absolute()) else {
            return false;
        };
        let resolved_dir = resolve(dir);
        let has_git = |p: &Path| p.components().any(|part| part.as_os_str() == ".git");
        let overlaps = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        if overlaps(&resolved_dir, &self.checkout) || has_git(&resolved_dir) {
            return false;
        }
        if roots
            .shared
            .iter()
            .chain(named)
            .chain(&self.protected)
            .any(|root| overlaps(&resolved_dir, root))
        {
            return false;
        }
        let resolved_path = resolve(path);
        resolved_path.starts_with(&resolved_dir)
            && !has_git(&resolved_path)
            && self.place(&resolved_path) == Place::Outside
            && !self.hard_linked_into_shared(&resolved_path)
    }

    fn refusal_antigravity(&self, payload: &Value) -> Option<String> {
        let Some(tool_name) = payload
            .pointer("/toolCall/name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Some(UNREADABLE.into());
        };
        let args = payload.pointer("/toolCall/args");
        let cwd = payload
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| self.checkout.clone(), PathBuf::from);
        let artifact_dir = payload
            .get("artifactDirectoryPath")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        match AgyToolCall::parse(tool_name, args) {
            AgyToolCall::Allowed => None,
            AgyToolCall::InvokeSubagent { isolated: false } => None,
            AgyToolCall::InvokeSubagent { isolated: true } => Some(
                "Refused `invoke_subagent` with an isolated workspace: use `create_workstream` and \
`spawn_agent` to create worktrees under Hyprlayer."
                    .into(),
            ),
            AgyToolCall::ManageTask {
                action: Some("list" | "status" | "kill"),
            } => None,
            AgyToolCall::ManageTask { .. } => Some(
                "Refused `manage_task` input to a running shell: the guard cannot inspect commands \
sent to a running task. Run a new `run_command` instead."
                    .into(),
            ),
            AgyToolCall::SendCommandInput => Some(
                "Refused `send_command_input`: the guard cannot inspect commands sent to a running \
shell. Run a new `run_command` instead."
                    .into(),
            ),
            AgyToolCall::RunWorkflow => Some(
                "Refused `run_workflow`: workflows execute Python outside the Lead guard. Use \
hyprlayer MCP tools or spawn an agent in a workstream instead."
                    .into(),
            ),
            AgyToolCall::Swarm => Some(
                "Refused `swarm`: use `create_workstream` and `spawn_agent` to run agents under \
Hyprlayer."
                    .into(),
            ),
            AgyToolCall::RunCommand { persistent: true, .. } => Some(
                "Refused `run_command` with a persistent terminal: the guard cannot track state \
across persistent terminals. Run a plain `run_command` instead."
                    .into(),
            ),
            AgyToolCall::RunCommand {
                persistent: false,
                command,
                cwd: raw_cwd,
            } => {
                let Some(command) = command else {
                    return Some(UNREADABLE.into());
                };
                if self.names_protected_root(command) {
                    return Some("The Lead cannot touch Hyprlayer's guard configuration.".into());
                }
                let cmd_cwd = match raw_cwd {
                    Some(raw) => match under(&cwd, raw) {
                        Some(path) => path,
                        None => return Some(UNREADABLE.into()),
                    },
                    None => cwd,
                };
                let refused = if cfg!(windows) {
                    match powershell::read(command) {
                        Err(why) => Some(why),
                        Ok(steps) => self.steps_refused(&cmd_cwd, &steps),
                    }
                } else {
                    self.dotfiles.set(matches_dotfiles(command));
                    let script = shell::parse(command);
                    Walk::new(self, &cmd_cwd).script(&script)
                };
                refused.map(|what| self.format_refusal(&what))
            }
            AgyToolCall::FileEdit { paths } => {
                if paths.is_empty() {
                    return Some(UNREADABLE.into());
                }
                let allowed = paths.iter().all(|raw| {
                    under(&cwd, raw).is_some_and(|resolved| {
                        self.may_edit(&resolved, false)
                            || self.may_edit_artifact(&resolved, artifact_dir.as_deref())
                    })
                });
                (!allowed).then(|| self.format_refusal("a file edit"))
            }
            AgyToolCall::Unknown(other) => Some(format!(
                "The Lead's guard does not recognize tool `{other}`, so it refused it. Use a \
standard read, edit, or shell tool or a hyprlayer MCP tool instead."
            )),
        }
    }

    fn folders(&self) -> String {
        let writable = self.roots.iter().flat_map(|roots| &roots.writable);
        let mut seen = std::collections::HashSet::new();
        let all: Vec<&PathBuf> = (self.scratch.iter().chain(writable))
            .filter(|folder| seen.insert(*folder))
            .collect();
        let named: Vec<String> = all
            .iter()
            .take(FOLDERS_NAMED)
            .map(|folder| format!("`{}`", dunce::simplified(folder).display()))
            .collect();
        match (named.is_empty(), all.len() - named.len()) {
            (true, _) => String::new(),
            (false, 0) => format!(": {}", named.join(", ")),
            (false, more) => format!(": {} and {more} more", named.join(", ")),
        }
    }

    #[cfg(unix)]
    fn links_out_of_time(&self) -> bool {
        self.links.borrow().out_of_time
    }

    #[cfg(windows)]
    fn links_out_of_time(&self) -> bool {
        false
    }

    #[cfg(unix)]
    fn hard_linked_into_shared(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;

        let path = resolve(path);
        let Ok(metadata) = std::fs::metadata(&path) else {
            return false;
        };
        let identity = |meta: &std::fs::Metadata| (meta.dev(), meta.ino());
        if metadata.is_dir() {
            // WHY: a folder's links are its own subfolders, so it's shared only by lying in a shared one.
            let above: Vec<_> = (path.ancestors())
                .filter_map(|dir| std::fs::metadata(dir).ok())
                .map(|meta| identity(&meta))
                .collect();
            return (self.roots.iter().flat_map(|roots| &roots.shared))
                .filter_map(|root| std::fs::metadata(root).ok())
                .any(|root| above.contains(&identity(&root)));
        }
        if metadata.nlink() <= 1 {
            return false;
        }
        (self.roots.as_ref()).is_some_and(|roots| self.linked_by(roots, identity(&metadata)))
    }

    // WHY: a shared folder can hold a million files, so one walk answers every file the call names.
    #[cfg(unix)]
    fn linked_by(&self, roots: &Roots, file: (u64, u64)) -> bool {
        use std::os::unix::fs::MetadataExt;

        let mut search = self.links.borrow_mut();
        let LinkSearch {
            pending,
            linked,
            out_of_time,
        } = &mut *search;
        let pending = pending.get_or_insert_with(|| roots.shared.clone());
        while !*out_of_time && !linked.contains(&file) {
            if self.remaining().is_zero() {
                *out_of_time = true;
                return true;
            }
            let Some(folder) = pending.pop() else {
                return false;
            };
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                // WHY: one folder can hold a million files itself.
                if self.remaining().is_zero() {
                    *out_of_time = true;
                    return true;
                }
                match entry.metadata() {
                    Ok(meta) if meta.is_dir() => pending.push(entry.path()),
                    Ok(meta) if meta.nlink() > 1 => {
                        linked.insert((meta.dev(), meta.ino()));
                    }
                    _ => {}
                }
            }
        }
        true
    }

    #[cfg(windows)]
    fn hard_linked_into_shared(&self, path: &Path) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        let Ok(file) = std::fs::File::open(resolve(path)) else {
            return false;
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle stays open for the call and `info` is a valid out pointer.
        let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        read != 0 && info.nNumberOfLinks > 1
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
    linked: std::rc::Rc<std::cell::Cell<bool>>,
    guessed: bool,
    // WHY: a `cd` to a folder that isn't there leaves the walk where it was, and a reason says so.
    missing: Option<PathBuf>,
}

impl<'g> Walk<'g> {
    fn new(guard: &'g Guard<'g>, cwd: &Path) -> Self {
        Walk {
            guard,
            at: cwd.to_path_buf(),
            previous: None,
            pushed: Vec::new(),
            vars: HashMap::new(),
            linked: Default::default(),
            guessed: false,
            missing: None,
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
            let path = self.expand(target);
            return Some(match path.contains(UNKNOWN) {
                true => format!(
                    "a shell redirect to `{}`, which the guard cannot resolve,",
                    target.text
                ),
                false => format!("a shell redirect{}", self.whereabouts(&path)),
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
        let plain: Vec<String> = words.iter().map(|w| w.replace(WILD, "")).collect();
        // WHY: `command -v` only looks names up.
        if plain[..program_start(&plain)].windows(2).any(|pair| {
            pair[0] == "command" && pair[1].starts_with('-') && pair[1].contains(['v', 'V'])
        }) {
            return None;
        }
        let env = (plain[..program_start(&plain)].iter())
            .rposition(|word| prefix_name(word) == Some("env"));
        if let Some((mut walk, command)) = env.and_then(|env| self.in_env(&words, env)) {
            return walk.simple(&command, fed);
        }
        // WHY: a prefix with nothing after it is itself the program, and may be a link to a shell.
        let start = match program_start(&plain) {
            end if end == plain.len() => plain.iter().rposition(|word| starts_program(word))?,
            start => start,
        };
        let (prefix, words) = words.split_at(start);
        let (_, args) = words.split_first()?;
        let started: Vec<&String> = (plain[..start].iter())
            .filter(|word| starts_program(word))
            .collect();
        if let Some(refused) = (started.iter().copied())
            .chain([&plain[start]])
            .find_map(|program| self.guard.program_refused(program, &self.at))
        {
            return Some(refused);
        }
        let program = base_name(&plain[start]);
        let program = program.as_str();
        // WHY: `CD` or `env cd` starts a program, which can't move the shell.
        let builtin = plain[start] == program && started.is_empty();
        let text = |args: &[String]| args.join(" ").replace(WILD, "");
        if self.linked.get() {
            return Some(format!(
                "`{program}` after `ln -s` in the same call: make a link in a call of its own"
            ));
        }
        let symbolic = |flag: &String| {
            flag == "--symbolic"
                || flag == "--symbolic-link"
                || (flag.starts_with('-') && !flag.starts_with("--") && flag.contains('s'))
        };
        if matches!(program, "ln" | "cp") && args.iter().any(symbolic) {
            self.linked.set(true);
        }
        match program {
            "cd" | "pushd" if builtin => {
                self.cd(program, args);
                None
            }
            "popd" if builtin => {
                self.missing = None;
                if let Some(to) = self.pushed.pop() {
                    self.previous = Some(std::mem::replace(&mut self.at, to));
                }
                None
            }
            "git" => {
                let options: Vec<String> = (simple.words[start + 1..].iter())
                    .flat_map(|word| self.options_in(word))
                    .collect();
                self.git(prefix, args, &options)
            }
            "find" => self.find_refused(args),
            "xargs" => self.xargs_refused(args),
            "eval" => self.clone().script(&shell::parse(&text(args))),
            sh if SHELLS.contains(&sh) => shell_command(args).and_then(|command| {
                self.clone()
                    .script(&shell::parse(&command.replace(WILD, "")))
            }),
            "cmd" | "powershell" | "pwsh" | "wsl" | "fsutil" | "subst" | "mountvol"
            | "diskpart" => Some(format!(
                "`{program}`, whose commands the guard doesn't read (run them directly)"
            )),
            "net" if args.first().is_some_and(|a| a.eq_ignore_ascii_case("use")) => {
                Some("`net use`".into())
            }
            "gh" if gh_checkout(args) && self.guard.place(&self.at) == Place::Shared => {
                Some("`gh pr checkout`".into())
            }
            "ln" if self.link_refused(args) => Some("`ln`".into()),
            _ => (shell_writes(program, args).into_iter())
                .find_map(|target| self.change_refused(program, target))
                .or_else(|| {
                    (tree_writes(program, args).into_iter())
                        .find_map(|top| self.change_refused(program, &format!("{top}{BELOW}")))
                }),
        }
    }

    fn change_refused(&self, program: &str, target: &str) -> Option<String> {
        // WHY: finding a file's other links takes seconds, and these change no file's content.
        let links = !matches!(program, "trash" | "chmod" | "chown" | "chgrp");
        let refused = |target: &str| self.guard.change_refused(&self.at, target, links);
        refused(target).then(|| {
            let top = target.split(BELOW).next().unwrap_or(target);
            match (top.contains(UNKNOWN), refused(top)) {
                (true, _) => format!(
                    "`{program}` on a path the guard can't read: write the path out, starting with \
`$HYPRLAYER_LEAD_SCRATCH` or your worktree's full path"
                ),
                (_, true) => format!("`{program}`{}", self.whereabouts(target)),
                _ => format!(
                    "`{program}` on `{}`, which holds folders that aren't yours (the main checkout, \
another agent's worktree or the user's own files): name only your own folder in it",
                    top.replace(WILD, "")
                ),
            }
        })
    }

    fn guesses(&self, target: &str) -> bool {
        self.guessed && !Path::new(target).has_root()
    }

    // WHY: a full path the guard would refuse too is no way out, so no reason advises one.
    fn whereabouts(&self, target: &str) -> String {
        if Path::new(target).has_root() {
            return String::new();
        }
        let passes = |folder: &Path| !self.guard.change_refused(folder, target, false);
        let real = resolve(&self.at);
        let at = match self.guessed {
            true => "in a folder the guard can't be sure of".to_string(),
            false => format!("in `{}`", real.display()),
        };
        if self.missing.as_deref().is_some_and(passes) {
            return format!(
                " {at}, because the `cd` before it goes to a folder that isn't there yet: use the full path"
            );
        }
        let elsewhere = (self.guessed || self.guard.place(&real) != Place::Owned)
            && self.guard.scratch.iter().any(|scratch| passes(scratch));
        match elsewhere {
            true => format!(" {at}: to write in a folder of your own, use its full path"),
            false => format!(" {at}"),
        }
    }

    fn find_refused(&self, args: &[String]) -> Option<String> {
        let starts = find_starts(args);
        let deletes = args.iter().any(|arg| arg == "-delete");
        let deleted = (starts.iter().filter(|_| deletes))
            .find_map(|start| self.change_refused("find -delete", &format!("{start}{BELOW}")));
        let run = |(in_folder, command): (bool, &[String])| {
            starts.iter().find_map(|start| {
                let mut walk = self.clone();
                let found = match in_folder {
                    true => {
                        walk.cd("cd", &[start.to_string()]);
                        "."
                    }
                    false => start,
                };
                let found = format!("{found}{BELOW}");
                let words: Vec<String> = (command.iter())
                    .map(|word| bare_token(word).replace("{}", &found))
                    .collect();
                walk.simple(&literals(&words), false)
            })
        };
        deleted.or_else(|| find_commands(args).find_map(run))
    }

    fn xargs_refused(&self, args: &[String]) -> Option<String> {
        let args: Vec<String> = args.iter().map(|arg| bare_token(arg)).collect();
        let (taken, options) = xargs_options(&args);
        let command = &args[taken..];
        let program = command.get(program_start(command))?;
        if base_name(program) != "git" {
            return None;
        }
        let read = UNKNOWN.to_string();
        let token = (options.iter().rev()).find_map(|(flag, value)| match (flag, *value) {
            ('i', "") => Some("{}"),
            ('I' | 'J' | 'i', token) => Some(token).filter(|token| !token.is_empty()),
            _ => None,
        });
        let words: Vec<String> = match token {
            Some(token) => (command.iter())
                .map(|word| word.replace(token, &read))
                .collect(),
            None => command.iter().cloned().chain([read]).collect(),
        };
        self.clone().simple(&literals(&words), false)
    }

    fn in_env(&self, words: &[String], env: usize) -> Option<(Self, Simple)> {
        let plain: Vec<String> = (words[env + 1..].iter())
            .map(|word| word.replace(WILD, ""))
            .collect();
        let (taken, options) = env_options(&plain);
        let value = |flag: char| {
            let found = options.iter().rfind(|(name, _)| *name == flag);
            found.map(|(_, value)| value.to_string())
        };
        let (folder, split) = (value('C'), value('S'));
        if folder.is_none() && split.is_none() {
            return None;
        }
        let mut walk = self.clone();
        if let Some(folder) = folder {
            walk.cd("cd", &[folder]);
        }
        let split = shell::parse(&split.unwrap_or_default());
        let split = (split.0.into_iter())
            .flat_map(|item| match item.command {
                Command::Simple(simple) => simple.words,
                Command::Subshell(_) => Vec::new(),
            })
            .map(|word| word.literal().unwrap_or_else(|| UNKNOWN.into()));
        let command: Vec<String> = (words[..=env].iter().cloned())
            .chain(split)
            .chain(words[env + 1 + taken..].iter().cloned())
            .collect();
        Some((walk, literals(&command)))
    }

    fn options_in(&self, word: &Word) -> Vec<String> {
        let text: String = (word.parts.iter())
            .map(|part| match part {
                Part::Sub(script) => self.printed(script).unwrap_or_else(|| UNKNOWN.into()),
                part => self.expand_part(part),
            })
            .collect();
        let one_value = matches!(word.parts.as_slice(), [Part::Var(_) | Part::Sub(_)]);
        let words: Vec<String> = match one_value && !word.text.starts_with('"') {
            // WHY: bash splits an unquoted value into words.
            true => text.split_whitespace().map(str::to_string).collect(),
            false => brace_words(&text),
        };
        (words.into_iter())
            .filter(|word| word.starts_with('-'))
            .collect()
    }

    fn printed(&self, script: &Script) -> Option<String> {
        let [
            Item {
                command: Command::Simple(simple),
                ..
            },
        ] = script.0.as_slice()
        else {
            return None;
        };
        let words: Vec<String> = simple.words.iter().map(|w| self.expand(w)).collect();
        let (program, args) = words.split_first()?;
        matches!(program.as_str(), "echo" | "printf").then(|| args.join(" "))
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
        let place = |word: &str| under_one(&self.at, word).map(|path| self.guard.place(&path));
        sources
            .iter()
            .any(|source| place(source).is_none_or(|p| p == Place::Shared))
            && place(target).is_none_or(|p| p == Place::Owned)
    }

    fn cd(&mut self, program: &str, args: &[String]) {
        let dir = args.iter().find(|a| *a == "-" || !a.starts_with('-'));
        // An unknown directory may be the checkout.
        let resolved = dir.is_none_or(|dir| under_one(&self.at, dir).is_some());
        self.guessed = !resolved || self.guesses(dir.map_or("/", String::as_str));
        let from = self.missing.take();
        self.missing = (dir.filter(|dir| *dir != "-"))
            .and_then(|dir| under_one(from.as_deref().unwrap_or(&self.at), dir))
            .filter(|path| !path.is_dir());
        let to = match dir.map(String::as_str) {
            Some("-") => Some(
                self.previous
                    .clone()
                    .unwrap_or_else(|| self.guard.checkout.clone()),
            ),
            Some(dir) => match under_one(&self.at, dir) {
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

    fn git(&self, prefix: &[String], args: &[String], options: &[String]) -> Option<String> {
        let swapped = prefix
            .iter()
            .filter_map(|word| word.split_once('=').map(|(name, _)| name.to_string()))
            .chain(self.vars.keys().cloned())
            .find(|name| name.starts_with("GIT_") || GIT_SWAPS.contains(&name.as_str()));
        if let Some(name) = swapped {
            return Some(format!(
                "`{name}` set for git, which changes the repo, config or program it uses"
            ));
        }
        if let Some(name) = ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"]
            .into_iter()
            .find(|name| (self.guard.env)(name).is_some())
        {
            return Some(format!(
                "git while the Lead's environment sets `{name}`, a config file the guard doesn't read"
            ));
        }
        let mut dir = Some(self.at.clone());
        let mut i = 0;
        let (sub, rest) = loop {
            let arg = args.get(i)?;
            match arg.as_str() {
                "-C" => {
                    let value = args.get(i + 1).cloned().unwrap_or_else(|| UNKNOWN.into());
                    dir = dir.and_then(|d| under_one(&d, &value));
                    i += 2;
                }
                "--no-pager"
                | "-P"
                | "--no-optional-locks"
                | "--literal-pathspecs"
                | "--no-replace-objects"
                | "--version" => i += 1,
                flag if flag.starts_with('-') => {
                    return Some(format!(
                        "`git {flag}`: before the subcommand the guard allows only -C and --no-pager"
                    ));
                }
                sub => break (sub, &args[i + 1..]),
            }
        };
        let tree = match sub {
            "version" if !asks_help(rest) => None,
            _ => {
                let tree = dir
                    .ok_or_else(|| {
                        "git in a folder the guard can't resolve: name the folder in full"
                            .to_string()
                    })
                    .and_then(|dir| self.guard.git_repo(&resolve(&dir)));
                match tree.map(|tree| (self.guard.git_config_refused(&tree), tree)) {
                    Err(refused) | Ok((Some(refused), _)) => return Some(refused),
                    Ok((None, tree)) => Some(tree),
                }
            }
        };
        let refused = match git_kind(sub, rest) {
            GitKind::Read => git_read_refused(sub, rest, options),
            GitKind::Fetch => fetch_refused(rest).or_else(|| {
                tree.as_deref()
                    .and_then(|tree| self.guard.fetch_mapping_refused(tree))
            }),
            GitKind::Push => self.guard.push_refused(rest, tree.as_deref()),
            GitKind::Write => Some(format!(
                "`git {sub}`: the Lead doesn't write with git. Commit your own worktree with \
`commit_workstream`, and leave branches, stashes and checkouts to a workstream"
            )),
            GitKind::Other => Some(format!(
                "`git {sub}`, which is neither a read the guard allows nor a plain `git fetch \
[<remote>]` or `git push <remote> <your branch>`"
            )),
        };
        let tree = tree.as_deref();
        let remote = (sub == "push").then(|| positionals(rest, &[]).first().copied());
        refused
            .or_else(|| self.guard.push_target_refused(tree?, remote??))
            .or_else(|| self.guard.git_child_refused(tree?, sub, rest))
    }

    /// A word as bash would expand it, with `UNKNOWN` for each part the guard can't know.
    fn expand(&self, word: &Word) -> String {
        (word.parts.iter())
            .map(|part| self.expand_part(part))
            .collect()
    }

    fn expand_part(&self, part: &Part) -> String {
        match part {
            Part::Lit {
                text,
                quoted: false,
            } => text
                .chars()
                .flat_map(|c| match c {
                    '*' | '?' | '[' | '{' => vec![WILD, c],
                    c => vec![c],
                })
                .collect(),
            Part::Lit { text, .. } => text.clone(),
            Part::Tilde(user) if user.is_empty() => self.lookup("HOME"),
            Part::Var(name) => self.lookup(name),
            Part::Digits => "0".into(),
            Part::Tilde(_) | Part::Opaque(_) | Part::Sub(_) => UNKNOWN.into(),
        }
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
        let [
            Item {
                command: Command::Simple(simple),
                ..
            },
        ] = script.0.as_slice()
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
        let dir = under(&self.at, &base)?;
        Some(format!(
            "{}{}{UNKNOWN}",
            dir.display(),
            std::path::MAIN_SEPARATOR
        ))
    }
}

fn under(dir: &Path, word: &str) -> Option<PathBuf> {
    if word.contains([UNKNOWN, WILD, BELOW]) {
        return None;
    }
    let path = Path::new(word);
    match path.components().next() {
        // WHY: Windows' join drops `dir` for `C:x`, which is relative to C:'s own current folder.
        Some(Component::Prefix(prefix)) if !path.has_root() => (drive(prefix.kind()).is_some()
            && drive(prefix.kind()) == dir_drive(dir))
        .then(|| dir.join(path.components().skip(1).collect::<PathBuf>())),
        _ => Some(dir.join(path)),
    }
}

/// WHY: PowerShell reads `/c/x` from the current drive, MSYS as `C:\x`; a cd or git path needs one.
fn under_one(dir: &Path, word: &str) -> Option<PathBuf> {
    (msys_path(word) == word)
        .then(|| under(dir, word))
        .flatten()
}

fn drive(prefix: Prefix<'_>) -> Option<u8> {
    match prefix {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter.to_ascii_uppercase()),
        _ => None,
    }
}

fn dir_drive(dir: &Path) -> Option<u8> {
    match dir.components().next() {
        Some(Component::Prefix(prefix)) => drive(prefix.kind()),
        _ => None,
    }
}

/// WHY: MSYS programs and Git Bash open `/c/x` and `/cygdrive/c/x` as `C:\x`.
fn msys_path(word: &str) -> std::borrow::Cow<'_, str> {
    let rest = (word.strip_prefix("/cygdrive/"))
        .or_else(|| word.strip_prefix('/'))
        .filter(|_| cfg!(windows));
    let mut chars = rest.unwrap_or_default().chars();
    match (rest, chars.next(), chars.next()) {
        (Some(rest), Some(letter), None | Some('/')) if letter.is_ascii_alphabetic() => format!(
            "{}:\\{}",
            letter.to_ascii_uppercase(),
            rest.get(2..).unwrap_or_default()
        )
        .into(),
        _ => word.into(),
    }
}

fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

fn remote(path: &Path) -> bool {
    matches!(path.components().next(), Some(Component::Prefix(prefix))
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

fn matches_dotfiles(command: &str) -> bool {
    let text = command.replace('_', "").to_lowercase();
    let word_end = |c: char| c.is_whitespace() || ";|&<>".contains(c);
    ["dotglob", "globdots", "globignore"].iter().any(|option| text.contains(option))
        // WHY: zsh's `*(D)` and bash's `*(.git)` match them with no option named.
        || command.split(word_end).any(|word| {
            let glob = word.find(['*', '?', ']']);
            glob.is_some_and(|glob| word[glob..].replace("$(", "").contains('('))
        })
}

fn glob_matches(pattern: &str, name: &str, dotfiles: bool) -> bool {
    #[derive(Clone, Copy)]
    enum Tok {
        Any,
        One,
        Lit(char),
    }
    // WHY: a shell's `*` leaves dotfiles out.
    if !dotfiles && name.starts_with('.') && pattern.starts_with(&format!("{WILD}*")) {
        return false;
    }
    let mut toks = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek().copied()) {
            (WILD, Some('*')) | (WILD, Some('{')) => {
                let close = match chars.next() {
                    Some('{') => Some('}'),
                    _ => None,
                };
                if let Some(close) = close {
                    chars.by_ref().find(|c| *c == close);
                }
                toks.push(Tok::Any);
            }
            (WILD, Some('?')) => {
                chars.next();
                toks.push(Tok::One);
            }
            (WILD, Some('[')) => {
                chars.next();
                chars.by_ref().find(|c| *c == ']');
                toks.push(Tok::One);
            }
            (c, _) => toks.extend(c.to_lowercase().map(Tok::Lit)),
        }
    }
    let name: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    fn matches(toks: &[Tok], name: &[char]) -> bool {
        match toks.split_first() {
            None => name.is_empty(),
            Some((Tok::Any, rest)) => (0..=name.len()).any(|skip| matches(rest, &name[skip..])),
            Some((Tok::One, rest)) => !name.is_empty() && matches(rest, &name[1..]),
            Some((Tok::Lit(c), rest)) => name.first() == Some(c) && matches(rest, &name[1..]),
        }
    }
    matches(&toks, &name)
}

const TREE_LIMIT: usize = 20_000;
const GIT: &str = if cfg!(windows) { "git.exe" } else { "git" };
const PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC;.PS1";

fn gitfile_target(tree: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(tree.join(".git")).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    Some(resolve(&tree.join(target)))
}

fn full_drive_path(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

fn under_git(raw: &str) -> bool {
    raw.split(['\\', '/'])
        .any(|part| part.eq_ignore_ascii_case(".git"))
}

// WHY: a short name like `DELEGA~1` reaches a folder whose long name the checks compare.
fn short_name(raw: &str) -> bool {
    raw.split(['\\', '/']).any(|part| {
        part.split_once('~')
            .is_some_and(|(_, tail)| tail.starts_with(|c: char| c.is_ascii_digit()))
    })
}

fn into_folder(destination: &str, source: &str) -> String {
    let name = source.rsplit(['\\', '/']).next().unwrap_or(source);
    match Path::new(destination).is_dir() {
        true => format!("{}\\{name}", destination.trim_end_matches(['\\', '/'])),
        false => destination.to_string(),
    }
}

fn literal(text: &str) -> Word {
    Word {
        parts: vec![Part::Lit {
            text: text.to_string(),
            quoted: true,
        }],
        text: text.to_string(),
    }
}

fn literals(words: &[String]) -> Simple {
    Simple {
        words: words.iter().map(|word| literal(word)).collect(),
        ..Simple::default()
    }
}

fn bare_token(word: &str) -> String {
    word.replace(&format!("{WILD}{{}}"), "{}")
}

fn brace_words(word: &str) -> Vec<String> {
    let group = (word.split_once(&format!("{WILD}{{")))
        .and_then(|(head, rest)| Some((head, rest.split_once('}')?)))
        .filter(|(_, (inner, _))| inner.contains(','));
    match group {
        Some((head, (inner, tail))) => (inner.split(','))
            .map(|choice| format!("{head}{choice}{tail}"))
            .collect(),
        None => vec![word.to_string()],
    }
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn runnable(name: &str, env: &Env) -> bool {
    let name = name.to_ascii_uppercase();
    env("PATHEXT")
        .unwrap_or_default()
        .split(';')
        .chain(PATHEXT.split(';'))
        .any(|ext| !ext.is_empty() && name.ends_with(&ext.to_ascii_uppercase()))
}

fn tree_refused(raw: &str, bad: impl Fn(&str) -> bool) -> Option<String> {
    let mut pending = vec![PathBuf::from(raw)];
    let mut seen = 0;
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if seen > TREE_LIMIT || is_link(&meta) || bad(&entry.file_name().to_string_lossy()) {
                return Some(format!(
                    "`{raw}`, a folder holding a link, a junction, a program or too much to check"
                ));
            }
            if meta.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    None
}

fn flag_names(args: &[String], valued: &str) -> Vec<String> {
    args.iter()
        .filter(|a| a.starts_with('-') && a.len() > 1)
        .flat_map(|a| match a.strip_prefix("--") {
            Some(long) => vec![format!("--{}", long.split('=').next().unwrap_or(long))],
            None => {
                let letters: Vec<char> = a[1..].chars().collect();
                let end = letters
                    .iter()
                    .position(|c| valued.contains(*c))
                    .map_or(letters.len(), |i| i + 1);
                letters[..end].iter().map(|c| format!("-{c}")).collect()
            }
        })
        .collect()
}

fn flag_given(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|a| {
        flags
            .iter()
            .any(|f| a == f || a.strip_prefix(f).is_some_and(|rest| rest.starts_with('=')))
    })
}

fn flag_values<'a>(args: &'a [String], short: &[char], long: &[&str]) -> Vec<&'a str> {
    args.iter()
        .enumerate()
        .filter_map(|(i, arg)| {
            let next = || args.get(i + 1).map(String::as_str);
            if let Some(rest) = arg.strip_prefix("--") {
                let (name, value) = rest
                    .split_once('=')
                    .map_or((rest, None), |(n, v)| (n, Some(v)));
                return long
                    .iter()
                    .any(|l| l.trim_start_matches('-') == name)
                    .then(|| value.or_else(next))
                    .flatten();
            }
            let cluster = arg.strip_prefix('-')?;
            let at = cluster.find(|c| short.contains(&c))?;
            let value = &cluster[at + 1..];
            match value.is_empty() {
                true => next(),
                false => Some(value),
            }
        })
        .collect()
}

fn tar_modes(args: &[String]) -> String {
    args.iter()
        .enumerate()
        .filter(|(i, a)| {
            (*i == 0 && !a.starts_with('-')) || (a.starts_with('-') && !a.starts_with("--"))
        })
        .map(|(_, a)| a.trim_start_matches('-').to_string())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitKind {
    Read,
    Fetch,
    Push,
    Write,
    Other,
}

fn git_kind(sub: &str, rest: &[String]) -> GitKind {
    let first = positionals(rest, &[]).first().copied();
    match sub {
        "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "ls-tree" | "grep"
        | "blame" | "merge-base" | "cat-file" | "describe" | "rev-list" | "shortlog"
        | "show-ref" | "for-each-ref" | "ls-remote" | "diff-tree" | "range-diff" | "name-rev"
        | "cherry" | "count-objects" | "version" | "check-ignore" | "whatchanged"
        | "merge-tree" | "archive" => GitKind::Read,
        "branch" if !branch_writes(rest) => GitKind::Read,
        "tag" if !tag_writes(rest) => GitKind::Read,
        "config" if !config_writes(rest) => GitKind::Read,
        "stash" if matches!(first, Some("list" | "show")) => GitKind::Read,
        "remote" if matches!(first, None | Some("show" | "get-url")) => GitKind::Read,
        "worktree" if first == Some("list") => GitKind::Read,
        "reflog" if matches!(first, None | Some("show")) => GitKind::Read,
        "fetch" => GitKind::Fetch,
        "push" => GitKind::Push,
        "branch" | "tag" | "config" | "stash" | "add" | "commit" | "checkout" | "switch"
        | "restore" | "rm" | "mv" | "merge" | "rebase" | "reset" | "cherry-pick" | "revert"
        | "pull" | "worktree" | "remote" | "update-ref" | "symbolic-ref" | "notes" | "replace" => {
            GitKind::Write
        }
        _ => GitKind::Other,
    }
}

fn git_read_refused(sub: &str, rest: &[String], options: &[String]) -> Option<String> {
    let hidden = |name: &str| name.contains([UNKNOWN, WILD]);
    let long = options
        .iter()
        .filter(|a| a.starts_with("--") && a.len() > 2)
        .map(|a| a.split('=').next().unwrap_or(a))
        .find(|name| {
            let known = name.split([UNKNOWN, WILD]).next().unwrap_or(name);
            (known.len() >= 3 || hidden(name))
                && GIT_PROGRAM_OPTIONS
                    .iter()
                    // WHY: an archive's prefix only names the folder inside it.
                    .filter(|danger| sub != "archive" || **danger != "--prefix")
                    .chain(match sub {
                        "config" => &GIT_CONFIG_PATHS[..],
                        "archive" => &["--remote"],
                        _ => &[],
                    })
                    .any(|danger| danger.starts_with(known))
        });
    let valued = match sub {
        "log" | "show" | "diff" | "diff-tree" | "whatchanged" => "efASG",
        _ => "efA",
    };
    let short = flag_names(options, valued).into_iter().find(|f| match sub {
        "grep" => f == "-O",
        "config" => f == "-f",
        "archive" => f == "-o" || hidden(f),
        _ => f == "-o",
    });
    if let Some(flag) = long.map(str::to_string).or(short) {
        if hidden(&flag) {
            return Some(format!(
                "`git {sub}` with an option the guard can't read, which could write a file: write \
the option out in full"
            ));
        }
        return Some(format!(
            "`git {sub} {flag}`, which writes a file or runs a program: print to the terminal \
instead"
        ));
    }
    (sub == "ls-remote")
        .then(|| {
            let named = positionals(rest, &["--sort"])
                .first()
                .is_none_or(|remote| remote_name(remote));
            let plain = rest.iter().all(|a| {
                !a.starts_with('-')
                    || matches!(
                        a.as_str(),
                        "--heads"
                            | "--tags"
                            | "--refs"
                            | "-q"
                            | "--quiet"
                            | "-h"
                            | "-t"
                            | "--branches"
                            | "--symref"
                            | "--get-url"
                    )
                    || a.starts_with("--sort=")
            });
            (!named || !plain).then(|| {
                "`git ls-remote` with a URL, a path or a program option: name a configured \
remote, as in `git ls-remote origin`"
                    .to_string()
            })
        })
        .flatten()
}

fn fetch_refused(rest: &[String]) -> Option<String> {
    let names: Vec<&String> = rest.iter().filter(|a| !a.starts_with('-')).collect();
    let plain = rest
        .iter()
        .filter(|a| a.starts_with('-'))
        .all(|a| matches!(a.as_str(), "--prune" | "-p" | "-q" | "--quiet"));
    // WHY: a refspec with no `:<dst>` lands only in FETCH_HEAD and the remote's tracking refs.
    let into_fetch_head = |spec: &&String| {
        !spec.contains(':') && !spec.starts_with(['+', '^']) && spec.as_str() != "tag"
    };
    let named = names
        .split_first()
        .is_none_or(|(remote, specs)| remote_name(remote) && specs.iter().all(into_fetch_head));
    (!plain || !named).then(|| {
        "`git fetch` with a path, a `<src>:<dst>` refspec or another option: the guard allows only \
`git fetch [--prune] [-q] [<remote> [<ref>…]]`"
            .to_string()
    })
}

fn remote_name(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with(['.', '-'])
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn config_entries(text: &str) -> Vec<(String, String)> {
    let mut section = String::new();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']))
        .filter_map(|line| match line.strip_prefix('[') {
            Some(header) => {
                let header = header.split(']').next().unwrap_or("");
                let (name, sub) = header.split_once([' ', '\t']).unwrap_or((header, ""));
                section = match sub.trim().trim_matches('"') {
                    "" => name.to_ascii_lowercase(),
                    sub => format!("{}.{sub}", name.to_ascii_lowercase()),
                };
                let inline = line.split_once(']').map_or("", |(_, rest)| rest.trim());
                (!inline.is_empty())
                    .then_some(inline)
                    .and_then(|kv| entry(&section, kv))
            }
            None => entry(&section, line),
        })
        .collect()
}

fn entry(section: &str, line: &str) -> Option<(String, String)> {
    let (key, value) = line.split_once('=').unwrap_or((line, "true"));
    let key = key.trim().to_ascii_lowercase();
    (!key.is_empty()).then(|| (format!("{section}.{key}"), value.trim().to_string()))
}

fn config_redirects(key: &str, value: &str) -> bool {
    let boolean = matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0" | ""
    );
    match key {
        "core.worktree" => true,
        "core.fsmonitor" => !boolean,
        _ => false,
    }
}

// WHY: a shell, ssh, gh or git runs what these hold, so the Lead may not write them.
fn personal_files(env: &Env) -> Vec<PathBuf> {
    let homes = ["HOME", "USERPROFILE"].into_iter().filter_map(env);
    let in_home = homes.map(PathBuf::from).flat_map(|home| {
        [
            ".gitconfig",
            ".config/git",
            ".config/gh",
            ".cargo",
            ".rustup",
            ".ssh",
            ".local/bin",
            ".profile",
            ".bashrc",
            ".bash_profile",
            ".bash_login",
            ".zshenv",
            ".zprofile",
            ".zshrc",
            ".zlogin",
            "Documents/PowerShell",
            "Documents/WindowsPowerShell",
            "AppData/Roaming/GitHub CLI",
            ".claude/settings.json",
            ".claude/settings.local.json",
            ".claude/hooks",
            ".codex/config.toml",
            "Library/LaunchAgents",
            ".netrc",
            "_netrc",
            ".git-credentials",
        ]
        .map(|part| part.split('/').fold(home.clone(), |at, p| at.join(p)))
    });
    let named = [
        ("XDG_CONFIG_HOME", "git"),
        ("XDG_CONFIG_HOME", "gh"),
        ("APPDATA", "GitHub CLI"),
        ("CARGO_HOME", ""),
        ("RUSTUP_HOME", ""),
        ("GH_CONFIG_DIR", ""),
        ("ZDOTDIR", ""),
        ("CLAUDE_CONFIG_DIR", "settings.json"),
        ("CLAUDE_CONFIG_DIR", "settings.local.json"),
        ("CLAUDE_CONFIG_DIR", "hooks"),
        ("CODEX_HOME", "config.toml"),
    ]
    .into_iter()
    .filter_map(|(name, part)| env(name).map(|dir| PathBuf::from(dir).join(part)));
    in_home.chain(named).collect()
}

#[derive(Clone)]
struct ConfigEntry {
    origin: Option<PathBuf>,
    key: String,
    value: String,
}

const GIT_CONFIG_BUDGET: Duration = Duration::from_secs(2);

fn read_config(tree: &Path, git: &OwnGit, env: &Env, remaining: Duration) -> GitRead<Config> {
    let output = match git_output(
        tree,
        git,
        &["config", "--list", "--show-origin", "-z"],
        remaining,
    ) {
        GitRead::Ok(output) => output,
        GitRead::Failed => return GitRead::Failed,
        GitRead::TimedOut => return GitRead::TimedOut,
    };
    let fields: Vec<&str> = output.split('\0').collect();
    let home = env("HOME").or_else(|| env("USERPROFILE"));
    GitRead::Ok(
        fields
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[origin, entry]| {
                let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
                ConfigEntry {
                    origin: origin
                        .strip_prefix("file:")
                        .map(|file| tree.join(home_path(file, home.as_deref()))),
                    key: config_key(key),
                    value: value.to_string(),
                }
            })
            .collect(),
    )
}

fn git_output(tree: &Path, git: &OwnGit, args: &[&str], remaining: Duration) -> GitRead<String> {
    let budget = GIT_CONFIG_BUDGET.min(remaining);
    if budget.is_zero() {
        return GitRead::TimedOut;
    }
    let exec = Exec::new(&git.program)
        .env("PATH", &git.path)
        // WHY: cmd searches its working folder first, so a `git.cmd` run from its own finds itself.
        .cwd(system_dir())
        .arg("-C")
        .arg(tree)
        .args(args.iter().copied())
        .discard_stderr()
        .timeout(budget);
    let runtime = tokio::runtime::Handle::current();
    let run = std::thread::spawn(move || runtime.block_on(exec.run()));
    match run.join() {
        Ok(Ok(out)) => GitRead::Ok(out.stdout),
        Ok(Err(hyprlayer_core::CoreError::ExecTimeout { .. })) => GitRead::TimedOut,
        Ok(Err(_)) | Err(_) => GitRead::Failed,
    }
}

fn system_dir() -> PathBuf {
    match cfg!(windows) {
        true => std::env::var_os("SystemRoot").map_or_else(|| "C:\\Windows".into(), PathBuf::from),
        false => "/".into(),
    }
}

// WHY: an extensionless Windows `git` is a script for Git Bash, which the guard never starts.
fn wrapper(git: &Path) -> bool {
    let shebang = || {
        let mut start = [0; 2];
        std::fs::File::open(git)
            .and_then(|mut file| file.read_exact(&mut start))
            .is_ok_and(|()| start == *b"#!")
    };
    match cfg!(windows) {
        true => !git
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
        false => shebang(),
    }
}

// WHY: a wrapper that finds itself on PATH starts itself for good; its place stays filled, since one may drop the first entry by position.
fn path_without(git: &Path, dirs: &[PathBuf]) -> Option<std::ffi::OsString> {
    let program = resolve(git);
    let holds = |dir: &PathBuf| {
        git_files(std::slice::from_ref(dir)).any(|found| resolve(&found) == program)
    };
    let empty = match cfg!(windows) {
        true => system_dir(),
        false => "/dev/null".into(),
    };
    std::env::join_paths((dirs.iter()).map(|dir| if holds(dir) { &empty } else { dir })).ok()
}

// WHY: git's section and key names ignore case, but a subsection (a branch or remote name) keeps it.
fn config_key(key: &str) -> String {
    match (key.split_once('.'), key.rsplit_once('.')) {
        (Some((section, _)), Some((middle, name))) if middle.len() > section.len() => format!(
            "{}{}.{}",
            section.to_ascii_lowercase(),
            &middle[section.len()..],
            name.to_ascii_lowercase()
        ),
        _ => key.to_ascii_lowercase(),
    }
}

fn home_path(path: &str, home: Option<&str>) -> PathBuf {
    let rest =
        (path.strip_prefix("~/")).or_else(|| path.strip_prefix("~\\").filter(|_| cfg!(windows)));
    match (rest, home) {
        (Some(rest), Some(home)) => Path::new(home).join(rest),
        _ => PathBuf::from(path),
    }
}

// WHY: an include git hasn't found yet is one the Lead could create.
fn config_named_files(entries: &[ConfigEntry], checkout: &Path, env: &Env) -> Vec<PathBuf> {
    entries
        .iter()
        .flat_map(|entry| config_paths(entry, checkout, env))
        .collect()
}

// WHY: git takes these as paths, relative ones against the work tree, never from PATH.
fn config_paths(entry: &ConfigEntry, tree: &Path, env: &Env) -> Vec<PathBuf> {
    let home = env("HOME").or_else(|| env("USERPROFILE"));
    let section = entry.key.split('.').next().unwrap_or("");
    let name = entry.key.rsplit('.').next().unwrap_or("");
    let as_path = |base: &Path| vec![base.join(home_path(&entry.value, home.as_deref()))];
    match (section, name) {
        ("include" | "includeif", "path") => as_path(
            entry
                .origin
                .as_ref()
                .and_then(|o| o.parent())
                .unwrap_or(tree),
        ),
        ("core", "hookspath" | "excludesfile" | "attributesfile") => as_path(tree),
        // WHY: git runs these whole, with no shell to split them at a space.
        ("gpg", "program") | ("core", "askpass") => match entry.value.contains(['/', '\\']) {
            true => as_path(tree),
            false => path_lookup(&entry.value, tree, env).into_iter().collect(),
        },
        _ if runs_program(&entry.key, &entry.value) => named_programs(&entry.value, tree, env),
        _ => Vec::new(),
    }
}

fn runs_program(key: &str, value: &str) -> bool {
    let section = key.split('.').next().unwrap_or("");
    let name = key.rsplit('.').next().unwrap_or("");
    let boolean = matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0" | ""
    );
    match (section, name) {
        ("core", "fsmonitor") | ("pager", _) => !boolean,
        ("core", "pager" | "sshcommand" | "editor" | "gitproxy")
        | ("core", "alternaterefscommand")
        | ("sequence", "editor")
        | ("diff", "external" | "textconv" | "command")
        | ("filter", "clean" | "smudge" | "process")
        | ("merge", "driver")
        | ("credential", "helper")
        | ("interactive", "difffilter")
        | ("uploadpack", "packobjectshook")
        | ("remote", "uploadpack" | "receivepack") => true,
        _ => false,
    }
}

// WHY: a relative or empty PATH entry is searched from wherever the program starts.
fn path_lookup(name: &str, at: &Path, env: &Env) -> Option<PathBuf> {
    path_matches(name, at, env).into_iter().next()
}

fn path_matches(name: &str, at: &Path, env: &Env) -> Vec<PathBuf> {
    let extensions: Vec<String> = std::iter::once(String::new())
        .chain(path_extensions(env))
        .collect();
    files_in(&path_dirs(at, env), name, &extensions).collect()
}

fn path_dirs(at: &Path, env: &Env) -> Vec<PathBuf> {
    let home = env("HOME").or_else(|| env("USERPROFILE"));
    env("PATH").map_or_else(Vec::new, |path| {
        std::env::split_paths(&path)
            .map(|dir| at.join(home_path(&dir.to_string_lossy(), home.as_deref())))
            .collect()
    })
}

// WHY: bash expands a `~` left in PATH; zsh, cmd and PowerShell take it as a folder's name.
fn path_readings(at: &Path, env: &Env) -> Vec<Vec<PathBuf>> {
    let literal = env("PATH").map_or_else(Vec::new, |path| {
        std::env::split_paths(&path)
            .map(|dir| at.join(dir))
            .collect()
    });
    let mut readings = vec![path_dirs(at, env), literal];
    readings.dedup();
    readings
}

fn path_extensions(env: &Env) -> Vec<String> {
    match cfg!(windows) {
        true => env("PATHEXT")
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .map(str::to_ascii_lowercase)
            .collect(),
        false => Vec::new(),
    }
}

fn files_in<S: AsRef<str>>(
    dirs: &[PathBuf],
    name: &str,
    extensions: &[S],
) -> impl Iterator<Item = PathBuf> {
    dirs.iter()
        .flat_map(move |dir| {
            (extensions.iter()).map(move |ext| dir.join(format!("{name}{}", ext.as_ref())))
        })
        .filter(|file| file.is_file())
}

fn git_files(dirs: &[PathBuf]) -> impl Iterator<Item = PathBuf> {
    let extensions: &[&str] = match cfg!(windows) {
        true => &["", ".com", ".exe", ".bat", ".cmd", ".ps1"],
        false => &[""],
    };
    files_in(dirs, "git", extensions)
}

fn shell_matches(
    name: &str,
    at: &Path,
    in_cwd: bool,
    env: &Env,
) -> (Vec<PathBuf>, Vec<Vec<PathBuf>>) {
    let readings = path_readings(at, env);
    if cfg!(not(windows)) {
        let found: Vec<Vec<PathBuf>> = (readings.iter())
            .map(|dirs| files_in(dirs, name, &[""]).collect())
            .collect();
        return (found[0].clone(), found);
    }
    let bare = [String::new()];
    let typed = &bare[..usize::from(Path::new(name).extension().is_some())];
    let extensions = path_extensions(env);
    let script = [".ps1".to_string()];
    // WHY: Windows answers each lookup slowly, so every shell picks from one pass over PATH.
    let every = [&bare[..], &script, &extensions, &[".exe".to_string()]].concat();
    let mut searched = readings.concat();
    searched.sort();
    searched.dedup();
    let present: Vec<PathBuf> = files_in(&searched, name, &every).collect();
    let pick = |dirs: &[PathBuf], extensions: &[String]| -> Vec<PathBuf> {
        dirs.iter()
            .flat_map(|dir| (extensions.iter()).map(move |ext| dir.join(format!("{name}{ext}"))))
            .filter(|file| present.contains(file))
            .collect()
    };
    // WHY: cmd looks in its working folder before PATH.
    let cwd: Vec<PathBuf> = (in_cwd && env("NoDefaultCurrentDirectoryInExePath").is_none())
        .then(|| at.to_path_buf())
        .into_iter()
        .collect();
    let batch = [".com", ".exe", ".bat", ".cmd"].map(String::from);
    let cwd = files_in(&cwd, name, &[typed, &batch].concat()).collect::<Vec<_>>();
    let by_shell = (readings.iter())
        .flat_map(|dirs| {
            [
                [cwd.clone(), pick(dirs, &[typed, &extensions].concat())].concat(),
                // WHY: PowerShell runs a `.ps1`, which PATHEXT needn't list, ahead of the same folder's `.exe`.
                pick(dirs, &[&script[..], typed, &extensions].concat()),
                pick(dirs, &["", ".exe"].map(String::from)),
            ]
        })
        .collect();
    let on_path = pick(&readings[0], &[&bare[..], &extensions].concat());
    (on_path, by_shell)
}

fn git_child_commands(
    guard: &Guard,
    tree: &Path,
    sub: &str,
    args: &[String],
    entries: &[ConfigEntry],
) -> Vec<String> {
    let env = guard.env;
    let value = |key: &str| config_value(entries, key);
    let words = positionals(args, &["--sort"]);
    let default = || default_remote(tree, entries);
    let remotes = match sub {
        "fetch" | "push" => vec![words.first().copied().unwrap_or_else(default)],
        "ls-remote" if !flag_given(args, &["--get-url"]) => {
            vec![words.first().copied().unwrap_or_else(default)]
        }
        "remote"
            if words.starts_with(&["show"]) && words.len() > 1 && !flag_given(args, &["-n"]) =>
        {
            words[1..].to_vec()
        }
        _ => Vec::new(),
    };
    let transports: Vec<_> = remotes
        .iter()
        .flat_map(|remote| git_transports(remote, sub == "push", entries))
        .collect();
    let recursive_fetch = sub == "fetch" && tree.join(".gitmodules").is_file();
    let ssh = || {
        env("GIT_SSH_COMMAND")
            .or_else(|| value("core.sshcommand").map(str::to_string))
            .map_or_else(
                || vec![env("GIT_SSH").unwrap_or_else(|| "ssh".into())],
                |command| guard.shell_programs(&command, tree),
            )
    };
    // WHY: man starts the pager these name.
    let pagers = || {
        let named = ["MANPAGER", "PAGER"].into_iter().filter_map(env);
        named.flat_map(|pager| guard.shell_programs(&pager, tree))
    };
    let authenticated = recursive_fetch
        || transports.iter().any(|transport| {
            matches!(transport, GitTransport::Helper(helper) if matches!(helper.as_str(), "http" | "https" | "ftp" | "ftps"))
        });
    let credential_helpers = entries
        .iter()
        .filter(|_| authenticated)
        .filter_map(|entry| {
            let helper = entry.value.trim();
            if !entry.key.starts_with("credential.")
                || !entry.key.ends_with(".helper")
                || helper.starts_with('!')
            {
                return None;
            }
            let command = config_words(helper).into_iter().next()?;
            (!command.contains(['/', '\\'])).then(|| format!("git-credential-{command}"))
        });
    let connects_ssh = recursive_fetch || transports.contains(&GitTransport::Ssh);
    let local = recursive_fetch
        || transports
            .iter()
            .any(|transport| matches!(transport, GitTransport::Local(_)));
    let proxy = recursive_fetch || transports.contains(&GitTransport::Git);
    let pack = if sub == "push" {
        "git-receive-pack"
    } else {
        "git-upload-pack"
    };
    let keyed = |section: &'static str, name: &'static str| {
        (entries.iter())
            .filter(move |entry| {
                (entry.key.strip_prefix(section)).is_some_and(|rest| rest.ends_with(name))
            })
            .map(|entry| entry.value.as_str())
    };
    // WHY: git starts a viewer's `path` whole and hands its `cmd` to a shell.
    let viewers = || {
        ["man.", "browser."].into_iter().flat_map(move |section| {
            (keyed(section, ".path").map(str::to_string)).chain(
                keyed(section, ".cmd").flat_map(|command| guard.shell_programs(command, tree)),
            )
        })
    };
    let packed = || {
        let commands = [
            ("tar.", ".command"),
            ("filter.", ".smudge"),
            ("filter.", ".process"),
        ];
        (commands.into_iter())
            .flat_map(move |(section, name)| keyed(section, name))
            .flat_map(|command| guard.shell_programs(command, tree))
            .chain(ARCHIVE_PROGRAMS.map(str::to_string))
    };
    let merged =
        || keyed("merge.", ".driver").flat_map(|driver| guard.shell_programs(driver, tree));
    let fixed: &[&str] = match (asks_help(args), shows_signatures(sub, args, entries)) {
        (true, _) => &HELP_PROGRAMS,
        (_, true) => &SIGNATURE_PROGRAMS,
        _ => &[],
    };
    (!transports.is_empty())
        .then(|| "git".to_string())
        .into_iter()
        .chain(local.then(|| pack.to_string()))
        .chain(connects_ssh.then(ssh).into_iter().flatten())
        .chain(connects_ssh.then(|| env("SSH_ASKPASS")).flatten())
        .chain(authenticated.then(|| env("GIT_ASKPASS")).flatten())
        .chain(proxy.then(|| env("GIT_PROXY_COMMAND")).flatten())
        .chain(
            transports
                .into_iter()
                .filter_map(|transport| match transport {
                    GitTransport::Helper(helper) => Some(format!("git-remote-{helper}")),
                    _ => None,
                }),
        )
        .chain(credential_helpers)
        .chain(fixed.iter().map(|program| program.to_string()))
        .chain(asks_help(args).then(pagers).into_iter().flatten())
        .chain(asks_help(args).then(viewers).into_iter().flatten())
        .chain((sub == "archive").then(packed).into_iter().flatten())
        .chain((sub == "merge-tree").then(merged).into_iter().flatten())
        .collect()
}

// WHY: `git <sub> --help` is `git help <sub>`, which starts a manual viewer, and that a pager.
fn asks_help(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--help")
}

fn config_value<'a>(entries: &'a [ConfigEntry], key: &str) -> Option<&'a str> {
    (entries.iter().rfind(|e| e.key == key)).map(|e| e.value.as_str())
}

fn shows_signatures(sub: &str, args: &[String], entries: &[ConfigEntry]) -> bool {
    let logs = matches!(sub, "log" | "show" | "whatchanged" | "reflog" | "stash");
    let asked = |text: &str| text.contains("%G") || text.contains("%(signature");
    (args.iter()).any(|arg| arg == "--show-signature" || asked(arg))
        || (logs
            && entries.iter().any(|e| match e.key.as_str() {
                "log.showsignature" => !matches!(e.value.as_str(), "false" | "no" | "off" | "0"),
                key => (key == "format.pretty" || key.starts_with("pretty.")) && asked(&e.value),
            }))
}

fn default_remote<'a>(tree: &Path, entries: &'a [ConfigEntry]) -> &'a str {
    let dir = gitfile_target(tree).unwrap_or_else(|| tree.join(".git"));
    let head = std::fs::read_to_string(dir.join("HEAD")).unwrap_or_default();
    let upstream = (head.trim().strip_prefix("ref: refs/heads/"))
        .and_then(|branch| config_value(entries, &format!("branch.{branch}.remote")));
    let mut names =
        (entries.iter()).filter_map(|e| Some(e.key.strip_prefix("remote.")?.rsplit_once('.')?.0));
    let first = names.next();
    upstream
        .or_else(|| first.filter(|first| names.all(|name| name == *first)))
        .unwrap_or("origin")
}

#[derive(PartialEq)]
enum GitTransport {
    Local(String),
    Git,
    Ssh,
    Helper(String),
}

fn git_transports(remote: &str, push: bool, entries: &[ConfigEntry]) -> Vec<GitTransport> {
    let configured = |field: &str| {
        let key = format!("remote.{remote}.{field}");
        entries
            .iter()
            .filter(move |e| e.key == key)
            .map(|e| e.value.as_str())
    };
    if let Some(helper) = configured("vcs").next_back() {
        return vec![GitTransport::Helper(helper.to_string())];
    }
    let urls = |field| {
        let current: Vec<_> = configured(field)
            .rev()
            .take_while(|url| !url.is_empty())
            .collect();
        current.into_iter().rev()
    };
    let rewrite = |url: &str, kind: &str| {
        entries
            .iter()
            .rev()
            .filter_map(|e| {
                let base = e.key.strip_prefix("url.")?.strip_suffix(kind)?;
                Some((e.value.len(), base, url.strip_prefix(&e.value)?))
            })
            .max_by_key(|(len, _, _)| *len)
            .map(|(_, base, rest)| format!("{base}{rest}"))
    };
    let push_urls: Vec<_> = if push {
        urls("pushurl")
            .map(|url| rewrite(url, ".insteadof").unwrap_or_else(|| url.to_string()))
            .collect()
    } else {
        Vec::new()
    };
    let fetch_urls: Vec<_> = urls("url").collect();
    let fetch_urls = if fetch_urls.is_empty() {
        &[remote][..]
    } else {
        fetch_urls.as_slice()
    };
    let destinations = if !push_urls.is_empty() {
        push_urls
    } else {
        let aliases: Vec<_> = push
            .then_some(fetch_urls)
            .into_iter()
            .flatten()
            .filter_map(|url| rewrite(url, ".pushinsteadof"))
            .collect();
        if aliases.is_empty() {
            fetch_urls
                .iter()
                .take(if push { fetch_urls.len() } else { 1 })
                .map(|url| rewrite(url, ".insteadof").unwrap_or_else(|| url.to_string()))
                .collect()
        } else {
            aliases
        }
    };
    destinations.iter().map(|url| git_transport(url)).collect()
}

fn git_transport(url: &str) -> GitTransport {
    let scheme = url.find("::").into_iter().chain(url.find("://")).min();
    if let Some(end) = scheme {
        let protocol = &url[..end];
        return match (&url[end..end + 2], protocol) {
            ("::", _) => GitTransport::Helper(protocol.to_string()),
            (_, "ssh" | "git+ssh" | "ssh+git") => GitTransport::Ssh,
            (_, "git") => GitTransport::Git,
            (_, "file") => {
                let path = &url[end + 3..];
                let drive = path.strip_prefix('/').filter(|path| full_drive_path(path));
                GitTransport::Local(drive.unwrap_or(path).to_string())
            }
            _ => GitTransport::Helper(protocol.to_string()),
        };
    }
    let scp = !(cfg!(windows) && full_drive_path(url))
        && url
            .split(['/', '\\'])
            .next()
            .is_some_and(|first| first.contains(':'));
    match scp {
        true => GitTransport::Ssh,
        false => GitTransport::Local(msys_path(url).into_owned()),
    }
}

fn config_words(command: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (Vec::new(), String::new(), None);
    for c in command.chars() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() || matches!(c, '=' | ';' | '|' | '&') => {
                words.push(std::mem::take(&mut word))
            }
            (None, c) => word.push(c),
        }
    }
    words.push(word);
    words.retain(|word| !word.is_empty());
    words
}

fn named_programs(value: &str, tree: &Path, env: &Env) -> Vec<PathBuf> {
    let words = config_words(value.trim().trim_start_matches('!'));
    let home = env("HOME").or_else(|| env("USERPROFILE"));
    let on_path = words
        .first()
        .filter(|word| !word.contains(['/', '\\']))
        .and_then(|word| path_lookup(word, tree, env));
    words
        .iter()
        .filter(|word| word.contains(['/', '\\']))
        .map(|word| tree.join(home_path(word, home.as_deref())))
        .chain(on_path)
        .collect()
}

fn gh_refused(args: &[String]) -> Option<String> {
    let words = positionals(args, &["-R", "--repo"]);
    let pair = (
        words.first().copied().unwrap_or(""),
        words.get(1).copied().unwrap_or(""),
    );
    let flags = flag_names(args, "bFRtsmrB");
    let has = |names: &[&str]| names.iter().any(|n| flags.iter().any(|f| f == n));
    let allowed = match pair {
        ("", "") => !args.is_empty() && args.iter().all(|a| a == "--version"),
        ("version", "") => true,
        ("api" | "search", _) | ("auth", "status") => true,
        ("pr", "view" | "list" | "status" | "diff" | "checks") => true,
        ("issue", "view" | "list" | "status") => true,
        ("run", "view" | "list" | "watch") | ("repo", "view") => true,
        ("release" | "workflow", "view" | "list") => true,
        ("pr", "merge") => has(&["--squash", "-s", "--merge", "-m", "--rebase", "-r"]),
        ("pr" | "issue", "comment") => has(&["-b", "--body", "-F", "--body-file"]),
        _ => false,
    };
    (!allowed).then(|| {
        format!(
            "`gh {} {}`, which may prompt or write files: the guard allows gh reads, `pr merge` \
with a method flag and comments with --body",
            pair.0, pair.1
        )
    })
}

fn find_starts(args: &[String]) -> Vec<&str> {
    let flag = |arg: &&String| {
        (arg.strip_prefix('-'))
            .is_some_and(|flags| !flags.is_empty() && flags.chars().all(|c| "HLPEXdsx".contains(c)))
    };
    let starts: Vec<&str> = (args.iter().skip_while(flag))
        .map(String::as_str)
        .take_while(|arg| !arg.starts_with('-') && !matches!(*arg, "(" | "!"))
        .collect();
    match starts.is_empty() {
        true => vec!["."],
        false => starts,
    }
}

fn find_commands(args: &[String]) -> impl Iterator<Item = (bool, &[String])> {
    args.iter().enumerate().filter_map(|(i, arg)| {
        let in_folder = match arg.as_str() {
            "-exec" | "-ok" => false,
            "-execdir" | "-okdir" => true,
            _ => return None,
        };
        let command = args[i + 1..]
            .split(|word| word == ";" || word == "+")
            .next()?;
        Some((in_folder, command))
    })
}

fn starts_program(word: &str) -> bool {
    prefix_name(word).is_some() && !matches!(word, "command" | "exec" | "time" | "builtin")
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

fn tag_writes(rest: &[String]) -> bool {
    rest.iter().any(|arg| BRANCH_WRITES.contains(&arg.as_str()))
        || positionals(rest, &["-m", "--message", "-F", "--file"])
            .first()
            .is_some_and(|_| !rest.iter().any(|arg| arg == "--list" || arg == "-l"))
}

fn gh_checkout(args: &[String]) -> bool {
    args.windows(2).any(|pair| pair == ["pr", "checkout"])
}

fn branch_writes(rest: &[String]) -> bool {
    rest.iter().any(|arg| BRANCH_WRITES.contains(&arg.as_str()))
        || positionals(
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
        "tee" | "rm" | "rmdir" | "touch" | "mkdir" | "shred" | "unlink" | "trash" => {
            positionals(args, &[])
        }
        "mv" => (positionals(args, &[]).into_iter())
            .chain(into_folder_option(program, args).0)
            .collect(),
        "chmod" | "chown" | "chgrp" => {
            // WHY: `chmod -w x` gives the mode as a flag, so the first path is a target.
            let mode = |arg: &String| {
                (arg.strip_prefix('-'))
                    .is_some_and(|mode| mode.starts_with(['r', 'w', 'x', 's', 't', 'X', 'N']))
            };
            let named = args.iter().any(|arg| arg.starts_with("--ref"))
                || (program == "chmod" && args.iter().any(mode));
            let paths = positionals(args, &["--reference"]);
            paths.into_iter().skip(usize::from(!named)).collect()
        }
        "truncate" => positionals(args, &["-s", "-r"]),
        "cp" | "ln" | "install" | "rsync" => {
            let target = args
                .iter()
                .position(|a| a == "-t" || a == "--target-directory")
                .and_then(|i| args.get(i + 1));
            let last = positionals(args, &[]).last().copied();
            let (folder, paths) = into_folder_option(program, args);
            (target.map(String::as_str).or(last).into_iter())
                .chain(folder.or(paths.last().copied()))
                .collect()
        }
        "sed" => {
            let long = [("expression", 'e'), ("file", 'f'), ("in-place", 'i')];
            let (options, mut files) = all_options(args, "ef", "iI", &long);
            let given = |flags: [char; 2]| options.iter().any(|(flag, _)| flags.contains(flag));
            if !given(['i', 'I']) {
                return Vec::new();
            }
            let all = files.len();
            // WHY: BSD sed takes `''` after `-i` as the backup's suffix; to GNU's it's the script.
            files.retain(|file| !file.is_empty());
            let lone = files.len() == 1 && all > 1;
            if !given(['e', 'f']) && !files.is_empty() && !lone {
                files.remove(0);
            }
            files
        }
        "dd" => args.iter().filter_map(|a| a.strip_prefix("of=")).collect(),
        "tar" | "bsdtar" => {
            let modes = tar_modes(args);
            let extract = modes.contains('x') || flag_given(args, &["--extract", "--get"]);
            let create = modes.contains(['c', 'r', 'u'])
                || flag_given(args, &["--create", "--append", "--update"]);
            const VALUED: &str = "fCTXIbgKNVF";
            let long = [("directory", 'C'), ("cd", 'C'), ("file", 'f')];
            let (options, _) = all_options(args, VALUED, "", &long);
            // WHY: in `tar cfC out dir`, each letter takes the next word.
            let bundle = args.first().filter(|arg| !arg.starts_with('-'));
            let bundled = (bundle.iter())
                .flat_map(|letters| letters.chars().filter(|c| VALUED.contains(*c)))
                .zip(args.iter().skip(1).map(String::as_str))
                .filter(|(_, value)| *value != "-");
            let given: Vec<(char, &str)> = options.into_iter().chain(bundled).collect();
            let values = |flag: char| {
                given
                    .iter()
                    .filter(move |(f, _)| *f == flag)
                    .map(|(_, v)| *v)
            };
            let flags = flag_names(args, VALUED);
            let writes = |mode: char| {
                bundle.is_some_and(|letters| letters.contains(mode))
                    || flags.iter().any(|flag| *flag == format!("-{mode}"))
            };
            let mut targets: Vec<&str> = match extract {
                true => values('C').collect(),
                false => Vec::new(),
            };
            // WHY: tars disagree on the rarer spellings of `-C`, so those leave the current folder judged too.
            let plain = !flag_values(args, &['C'], &["--directory"]).is_empty();
            if extract && (targets.is_empty() || !plain) {
                targets.push(".");
            }
            if (create && !extract) || ['c', 'r', 'u'].into_iter().any(writes) {
                targets.extend(values('f'));
            }
            targets
        }
        "cargo" => {
            let sub = args
                .iter()
                .find(|a| !a.starts_with(['-', '+']))
                .map(String::as_str);
            let manifest = flag_values(args, &[], &["--manifest-path"]);
            let workspace = match manifest.is_empty() {
                true => vec!["."],
                false => manifest,
            };
            let edits = match sub {
                Some("fmt") => !args.iter().any(|a| a == "--check"),
                Some("clippy") => args.iter().any(|a| a == "--fix"),
                Some("fix" | "add" | "remove" | "rm" | "update" | "generate-lockfile") => true,
                _ => false,
            };
            let made = match sub {
                Some("new" | "init" | "vendor") => {
                    let after = args.iter().skip_while(|a| Some(a.as_str()) != sub).skip(1);
                    let named: Vec<&str> = after
                        .filter(|a| !a.starts_with('-'))
                        .map(String::as_str)
                        .take(1)
                        .collect();
                    match named.is_empty() {
                        true => vec!["."],
                        false => named,
                    }
                }
                _ => Vec::new(),
            };
            flag_values(
                args,
                &[],
                &["--target-dir", "--root", "--out-dir", "--artifact-dir"],
            )
            .into_iter()
            .chain(made)
            .chain(workspace.into_iter().filter(|_| edits))
            .collect()
        }
        "curl" => {
            let named = args.iter().any(|a| {
                a == "--remote-name"
                    || a == "--remote-name-all"
                    || (a.starts_with('-') && !a.starts_with("--") && a.contains('O'))
            });
            let mut out = flag_values(
                args,
                &['o', 'D', 'c'],
                &[
                    "--output",
                    "--output-dir",
                    "--dump-header",
                    "--cookie-jar",
                    "--trace",
                    "--trace-ascii",
                    "--stderr",
                    "--libcurl",
                    "--etag-save",
                ],
            );
            if named {
                out.push(".");
            }
            out
        }
        "xcopy" | "robocopy" => {
            let paths: Vec<&str> = (args.iter())
                .filter(|a| !a.starts_with('/'))
                .map(String::as_str)
                .collect();
            let moves = (program == "robocopy")
                && args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("/mov") || a.eq_ignore_ascii_case("/move"));
            let dest = paths.get(1).copied().unwrap_or(".");
            std::iter::once(dest)
                .chain(paths.first().copied().filter(|_| moves))
                .collect()
        }
        _ => Vec::new(),
    }
}

fn into_folder_option<'a>(program: &str, args: &'a [String]) -> (Option<&'a str>, Vec<&'a str>) {
    let (valued, long): (_, &[(&str, char)]) = match program {
        "install" => ("tSgmo", &[("target-directory", 't'), ("mode", 'm')]),
        "rsync" => (
            "eBTfM",
            &[
                ("exclude", 'f'),
                ("exclude-from", 'f'),
                ("include", 'f'),
                ("include-from", 'f'),
                ("files-from", 'f'),
                ("filter", 'f'),
                ("rsh", 'e'),
                ("rsync-path", 'e'),
            ],
        ),
        _ => ("tS", &[("target-directory", 't'), ("suffix", 'S')]),
    };
    let (options, paths) = all_options(args, valued, "", long);
    let folder = options.iter().rfind(|(flag, _)| *flag == 't');
    (folder.map(|(_, folder)| *folder), paths)
}

fn tree_writes<'a>(program: &str, args: &'a [String]) -> Vec<&'a str> {
    let recursive = || {
        let flags = flag_names(args, "");
        flags
            .iter()
            .any(|flag| flag == "-R" || flag == "--recursive")
    };
    match program {
        "rm" | "trash" => positionals(args, &[]),
        "mv" => {
            let mut paths = positionals(args, &["-t", "--target-directory"]);
            if into_folder_option(program, args).0.is_none() {
                paths.pop();
            }
            paths
        }
        "chmod" | "chown" | "chgrp" if recursive() => shell_writes(program, args),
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
                // WHY: unix takes `..` from where a symlink leads; Windows drops it by name first.
                if let Some(real) = cfg!(unix).then(|| normal.canonicalize().ok()).flatten() {
                    normal = real;
                }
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
