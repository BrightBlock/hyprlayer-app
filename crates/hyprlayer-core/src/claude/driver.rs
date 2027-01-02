use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::{Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, oneshot};

use super::context::{self, Places};
use super::history::{self, Start, UserRow};
use super::protocol::{self, Block, Origin, ParsedLine};
use crate::contract::driver::{
    AgentDriver, AskReply, AskTaken, ContextReply, KillFlag, LiveRewind, Message, Pace, UsageSoFar,
    declined_message, echoed_id, read_message,
};
use crate::contract::rules::AgentRule;
use crate::contract::turns::{Rewinds, questions_from_value};
use crate::error::{CoreError, Result};
use crate::pipeline::from_hyprlayer;
use crate::process::{Identity, orphan::force_kill_group};
use hyprlayer_models::agent::PermissionMode;
use hyprlayer_models::session::{
    ClientRef, CommandCause, ExitOutcome, QuestionAnswers, QuestionSubject, SessionEvent,
};

pub(crate) fn permission_mode_flag(mode: PermissionMode) -> &'static str {
    mode.as_str()
}

#[derive(Clone)]
pub struct SpawnConfig {
    pub claude_bin: PathBuf,
    pub cwd: PathBuf,
    pub session_id: String,
    pub permission_mode: PermissionMode,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub tools: Option<Vec<String>>,
    pub chat_hooks: Option<Value>,
    pub chat_guard_policy: Option<crate::agent_helpers::HelperGuardPolicy>,
    pub extra_settings: Option<serde_json::Map<String, Value>>,
    pub strict_mcp_config: bool,
    pub add_dirs: Vec<PathBuf>,
    pub resume: Option<String>,
    pub resume_at: Option<String>,
    pub rewound: bool,
    pub fork: bool,
    pub max_budget_usd: Option<f64>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub chrome: bool,
    /// `--autocompact`; `None`, or a claude that predates the flag, leaves claude's own window.
    pub auto_compact_window: Option<u32>,
    pub agent: Option<crate::pipeline::SessionAgent>,
    pub helper_agents: Vec<crate::agent_helpers::ResolvedHelper>,
    pub helper_ctl: Option<PathBuf>,
    pub append_system_prompt: Option<String>,
    /// Renders the system prompt fresh on every request, for a prompt the app may change between
    /// launches: claude otherwise resends the one it recorded on the conversation's first request.
    pub fresh_system_prompt: bool,
    pub env: Vec<(String, String)>,
    pub claude_config_dir: Option<PathBuf>,
    pub claude_managed_settings_files: Vec<PathBuf>,
    pub home_dir: Option<PathBuf>,
    /// `--mcp-config` JSON; variadic, which is safe here because `-p` stream-json takes no positional.
    pub mcp_config: Option<String>,
    pub has_hyprlayer_mcp: bool,
    pub plugin_dir: Option<PathBuf>,
    /// Holds the payloads too long for a command line; removed once claude exits.
    pub launch_dir: PathBuf,
    /// `None` reads as current.
    pub claude_version: Option<[u64; 3]>,
}

/// The first claude that reads `--agents` from a file.
const AGENTS_FILE_MIN: [u64; 3] = [2, 1, 281];
/// The first claude that takes `--autocompact`.
const AUTOCOMPACT_FLAG_MIN: [u64; 3] = [2, 1, 221];
/// The first claude that takes `--system-prompt-snapshot`.
const SYSTEM_PROMPT_SNAPSHOT_FLAG_MIN: [u64; 3] = [2, 1, 267];
// WHY: `get_context_usage` takes `detail` from this claude on.
const CONTEXT_DETAIL_MIN: [u64; 3] = [2, 1, 257];
/// Leaves room under cmd.exe's cap for the other args and batch quoting.
const INLINE_AGENTS_MAX: usize = 4096;

const STDERR_RING_LINES: usize = 200;
const EVENT_CHANNEL_CAP: usize = 1024;
const REWIND_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const RESUME_WAIT: Duration = Duration::from_secs(20);
const EXIT_WAIT: Duration = Duration::from_secs(10);
const REMOTE_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
const MOVE_TIMEOUT: Duration = Duration::from_secs(6);
const CONTEXT_TIMEOUT: Duration = Duration::from_secs(10);
const STOPPED: &str = "You were stopped before you had finished, and the user has not written since. \
    Say what this background task or message from hyprlayer reports, but do not start or go on with \
    the stopped work in this turn; offer to, once.";

struct RewindOutcome {
    rewound: bool,
    error: Option<String>,
}

struct Waiting {
    wire: String,
    echo: SessionEvent,
    unwritten: Option<String>,
    person: bool,
    next_step: bool,
}

struct Call {
    id: String,
    shell: bool,
    task: Option<String>,
    moved: bool,
}

/// A message written mid-turn waits in claude's queue until its next step, so
/// its echo waits for the `command_lifecycle` frame that says claude took it in.
#[derive(Default)]
struct Inbox {
    busy: bool,
    lifecycle: Option<bool>,
    waiting: Vec<Waiting>,
    shown_unread: HashMap<String, String>,
    calls: Vec<Call>,
    armed: Option<String>,
    cut: bool,
    /// Our messages claude has yet to settle; their frames are ours to swallow.
    own: HashSet<String>,
    given: HashSet<String>,
    /// Being withdrawn: claude's `cancelled` for these is the user's, not a drop.
    cancelling: HashSet<String>,
    /// Stdout ended: `Exited` follows, and the relay stores nothing after it.
    ended: bool,
    gone: bool,
    stop: Stop,
}

// WHY: claude's own terminal reminds the model of a stop when a background task then starts a
// turn, but not over stream-json, so a hook does. An unanswered hook blocks the turn, so it is
// asked for only once something was stopped. Claude calls it for each prompt it gives the model,
// waiting messages joined into one, and for none of the commands it answers itself.
#[derive(Default)]
struct Stop {
    hooked: bool,
    stands: bool,
    notices: HashMap<String, String>,
}

impl Stop {
    fn hook(&mut self) -> Option<String> {
        let hooked = std::mem::replace(&mut self.hooked, true);
        (!hooked).then(|| protocol::prompt_hook_json(&uuid::Uuid::new_v4().to_string()) + "\n")
    }

    fn turn_ended(&mut self, status: &str) {
        self.stands |= status == "interrupted";
    }

    fn reminder(&mut self, prompt: &str) -> Option<&'static str> {
        self.stands &= !self.instructs(prompt);
        self.stands.then_some(STOPPED)
    }

    fn instructs(&self, prompt: &str) -> bool {
        let mut notices: Vec<&str> = self.notices.values().map(String::as_str).collect();
        notices.sort_by_key(|notice| std::cmp::Reverse(notice.len()));
        let rest = notices
            .into_iter()
            .fold(prompt.to_string(), |rest, notice| {
                rest.replacen(notice, "", 1)
            });
        let rest = rest.trim();
        prompt.is_empty() || !(rest.is_empty() || rest.starts_with("<task-notification>"))
    }
}

impl Inbox {
    /// Nothing waiting either: claude starts a waiting message right after a `result`.
    fn idle(&self) -> bool {
        !self.busy && self.waiting.is_empty()
    }

    fn take(&mut self, wire: &str) -> Option<SessionEvent> {
        self.disarm(wire);
        let at = self.waiting.iter().position(|w| w.wire == wire)?;
        Some(self.waiting.remove(at).echo)
    }

    // WHY: claude keeps the uuid in its history, takes nothing but a uuid, and skips one it has seen.
    fn wire_id(&mut self, client_message_id: Option<&str>) -> String {
        let wire = client_message_id
            .and_then(|id| uuid::Uuid::try_parse(id).ok())
            .map(|id| id.to_string())
            .filter(|id| !self.given.contains(id))
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.given.insert(wire.clone());
        wire
    }

    fn disarm(&mut self, wire: &str) {
        self.armed = self.armed.take().filter(|armed| armed != wire);
    }

    fn turn_ended(&mut self) {
        self.busy = false;
        self.calls.clear();
        self.armed = None;
        self.cut = false;
    }

    // WHY: claude only moves a shell command to the background a few seconds in, once it has
    // reported it as a task, and an interrupt kills one that has not moved.
    fn due(&mut self, asking: &HashSet<String>) -> Vec<String> {
        if self.lifecycle.is_none() {
            return Vec::new();
        }
        let armed = self.armed.is_some();
        let next_step = self.waiting.iter().any(|w| w.next_step);
        let moves: Vec<String> = self
            .calls
            .iter_mut()
            .filter(|call| {
                call.task.is_some() && !call.moved && (armed || (call.shell && next_step))
            })
            .map(|call| {
                call.moved = true;
                own_control("background_tasks", json!({ "tool_use_id": call.id }))
            })
            .collect();
        let running = self.calls.iter().any(|call| !asking.contains(&call.id));
        let cut = self.armed.take_if(|_| !running).map(|wire| {
            self.cut = true;
            cut_for(&wire)
        });
        moves.into_iter().chain(cut).collect()
    }

    fn follow(&mut self, line: &ParsedLine) {
        match line {
            ParsedLine::Assistant {
                blocks,
                parent_id: None,
                ..
            } => self
                .calls
                .extend(blocks.iter().filter_map(|block| match block {
                    Block::ToolUse { id, name, .. } => movable(name).map(|shell| Call {
                        id: id.clone(),
                        shell,
                        task: None,
                        moved: false,
                    }),
                    _ => None,
                })),
            ParsedLine::User {
                blocks,
                parent_id: None,
                ..
            } => self.calls.retain(|call| {
                !blocks.iter().any(
                    |block| matches!(block, Block::ToolResult { tool_use_id, .. } if *tool_use_id == call.id),
                )
            }),
            ParsedLine::TaskStarted {
                task_id,
                tool_use_id,
            } => self
                .calls
                .iter_mut()
                .filter(|call| call.id == *tool_use_id)
                .for_each(|call| call.task = Some(task_id.clone())),
            ParsedLine::Result {
                is_error,
                subtype,
                terminal_reason,
                ..
            } => {
                self.turn_ended();
                self.stop.turn_ended(claude_turn_status(
                    *is_error,
                    subtype.as_deref(),
                    terminal_reason.as_deref(),
                ));
            }
            _ => {}
        }
    }

    // WHY: a claude that dies while it boots loses whatever it was written, so only the message
    // it boots for is written before it answers. One without lifecycle frames never says when it
    // took a message in, so those waiting echo at once.
    fn answers(&mut self, lifecycle: bool) -> (Vec<String>, Vec<SessionEvent>) {
        if self.lifecycle == Some(true) || (self.lifecycle.is_some() && !lifecycle) {
            return Default::default();
        }
        self.lifecycle = Some(lifecycle);
        let lines = self
            .waiting
            .iter_mut()
            .filter_map(|waiting| waiting.unwritten.take())
            .collect();
        let echoes = match lifecycle {
            true => Vec::new(),
            false => std::mem::take(&mut self.waiting)
                .into_iter()
                .map(|waiting| {
                    self.shown_unread
                        .extend(echoed_id(&waiting.echo).map(|id| (waiting.wire, id)));
                    waiting.echo
                })
                .collect(),
        };
        (lines, echoes)
    }

    // WHY: a claude without lifecycle frames shows that it read a message only by what it puts out
    // next, and its first `init` can come before that.
    fn read_by(&mut self, line: &ParsedLine) -> Vec<SessionEvent> {
        let answers = match line {
            ParsedLine::Init { .. } => self.lifecycle == Some(false),
            ParsedLine::Assistant {
                parent_id: None, ..
            }
            | ParsedLine::PartialText {
                parent_id: None, ..
            }
            | ParsedLine::CanUseTool { .. }
            | ParsedLine::Result { .. } => self.lifecycle != Some(true),
            _ => false,
        };
        match answers {
            true => self
                .shown_unread
                .drain()
                .map(|(_, id)| read_message(id))
                .collect(),
            false => Vec::new(),
        }
    }

    // WHY: a message on show is the turn a Stop cuts, so it is not given again; a notice of ours is.
    fn read_by_stop(&mut self) -> Vec<SessionEvent> {
        let notices = &self.stop.notices;
        self.shown_unread
            .extract_if(|wire, _| !notices.contains_key(wire))
            .map(|(_, id)| read_message(id))
            .collect()
    }

    fn unread_on_show(&self) -> Vec<String> {
        (self.shown_unread.iter())
            .filter(|(wire, _)| !self.stop.notices.contains_key(*wire))
            .map(|(_, id)| id.clone())
            .collect()
    }

    fn withdraw_unwritten(&mut self, client_message_id: &str) -> bool {
        let Some(wire) = self.wire_for(client_message_id) else {
            return false;
        };
        let unwritten = |waiting: &Waiting| waiting.wire == wire && waiting.unwritten.is_some();
        self.waiting.iter().any(unwritten) && {
            self.own.remove(&wire);
            self.take(&wire).is_some()
        }
    }

    fn moved(&self, task: &str) -> Option<SessionEvent> {
        let call = self
            .calls
            .iter()
            .find(|call| call.task.as_deref() == Some(task))?;
        Some(SessionEvent::BackgroundTaskUpdate {
            task_id: task.to_string(),
            tool_use_id: Some(call.id.clone()),
            status: "running".into(),
        })
    }

    fn wire_for(&self, client_message_id: &str) -> Option<String> {
        self.waiting.iter().find_map(|waiting| {
            matches!(&waiting.echo, SessionEvent::UserMessage { client_message_id: Some(id), .. } if id == client_message_id)
                .then(|| waiting.wire.clone())
        })
    }

    /// `None` for another command's frame; otherwise what our own frame emits.
    fn frame(&mut self, wire: &str, state: &str) -> Option<Vec<SessionEvent>> {
        if !self.own.contains(wire) {
            return None;
        }
        Some(match state {
            "queued" => Vec::new(),
            "started" => {
                self.busy = true;
                self.cut = false;
                let echo = self.take(wire);
                let read = echo.as_ref().and_then(echoed_id);
                let read = read.or_else(|| self.shown_unread.remove(wire));
                echo.into_iter().chain(read.map(read_message)).collect()
            }
            _ => {
                self.own.remove(wire);
                self.stop.notices.remove(wire);
                let withdrawn = self.cancelling.remove(wire);
                let shown = self.shown_unread.remove(wire);
                let read = shown.filter(|_| state == "completed").map(read_message);
                self.take(wire)
                    .filter(|_| !withdrawn)
                    .and_then(|echo| declined_message(&echo))
                    .or(read)
                    .into_iter()
                    .collect()
            }
        })
    }
}

/// cmd.exe, which runs claude's npm shim on Windows, refuses a command line over 8191 chars,
/// and the Lead's prompt alone nears that.
fn launch_file(dir: &Path, name: &str, contents: &str) -> std::io::Result<PathBuf> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let path = dir.join(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        builder.mode(0o700);
        options.mode(0o600);
        builder.create(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let mut file = options.open(&path)?;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        std::io::Write::write_all(&mut file, contents.as_bytes())?;
        Ok(path)
    }
    #[cfg(not(unix))]
    {
        builder.create(dir)?;
        std::io::Write::write_all(&mut options.open(&path)?, contents.as_bytes())?;
        Ok(path)
    }
}

fn build_agents_arg(
    config: &SpawnConfig,
    dir: &Path,
    disallowed_tools: &mut Vec<String>,
) -> Result<Option<std::ffi::OsString>> {
    use crate::agent_helpers::{
        attach_guard_hook, deny_rules_for_dropped, helper_guard_hook_entry, inline_agents_limit,
        is_windows_batch_command, pack_inline_agents_with_context,
    };

    if config.agent.is_none() && config.helper_agents.is_empty() {
        return Ok(None);
    }

    let mut base = serde_json::Map::new();
    let reserved = config.agent.as_ref().map(|a| a.name);
    if let Some(agent) = &config.agent {
        let mut def = serde_json::json!({
            "description": agent.description,
            "prompt": agent.prompt,
        });
        if !agent.disallowed_tools.is_empty() {
            def["disallowedTools"] = agent.disallowed_tools.into();
        }
        if let Some(hooks) = &agent.hooks {
            def["hooks"] = hooks.clone();
        }
        base.insert(agent.name.to_string(), def);
    }

    let log_ctx = format!("session {}", config.session_id);
    let mut prepared: Vec<(String, Value, Option<usize>)> = Vec::new();
    for (idx, helper) in config.helper_agents.iter().enumerate() {
        if reserved == Some(helper.name.as_str()) {
            continue;
        }
        let mut def = helper.definition.clone();
        if let Some(policy) = &helper.guard_policy {
            let Some(ctl) = config.helper_ctl.as_deref() else {
                disallowed_tools.extend(deny_rules_for_dropped(
                    std::slice::from_ref(&helper.name),
                    &log_ctx,
                ));
                continue;
            };
            let policy_json = serde_json::to_string(policy).unwrap_or_default();
            let policy_path = match launch_file(
                dir,
                &format!("helper-guard-{idx}.json"),
                &policy_json,
            ) {
                Ok(path) => path,
                Err(e) => {
                    tracing::warn!(
                        "{log_ctx}: denied helper '{}' because its guard policy could not be written: {e}",
                        helper.name
                    );
                    disallowed_tools.extend(deny_rules_for_dropped(
                        std::slice::from_ref(&helper.name),
                        &log_ctx,
                    ));
                    continue;
                }
            };
            let hook_entry = helper_guard_hook_entry(ctl, &policy_path, policy);
            attach_guard_hook(&mut def, hook_entry);
        }
        prepared.push((
            helper.name.clone(),
            Value::Object(def),
            helper.context_start(),
        ));
    }

    match config.claude_version.filter(|v| *v < AGENTS_FILE_MIN) {
        None => {
            let mut map = serde_json::Map::new();
            for (name, val, _) in prepared {
                map.insert(name, val);
            }
            for (name, val) in base {
                map.insert(name, val);
            }
            if map.is_empty() {
                return Ok(None);
            }
            let defs = Value::Object(map).to_string();
            let path = launch_file(dir, "agents.json", &defs)?;
            Ok(Some(path.into_os_string()))
        }
        Some(found) => {
            let base_json = Value::Object(base.clone()).to_string();
            if !base.is_empty() && cfg!(windows) && base_json.len() > INLINE_AGENTS_MAX {
                return Err(CoreError::BinaryTooOld {
                    name: "claude".into(),
                    found: found.map(|n| n.to_string()).join("."),
                    min: AGENTS_FILE_MIN.map(|n| n.to_string()).join("."),
                });
            }
            if cfg!(windows) && is_windows_batch_command(&config.claude_bin) && !prepared.is_empty()
            {
                let dropped: Vec<String> = prepared.into_iter().map(|(name, _, _)| name).collect();
                tracing::warn!(
                    "{log_ctx}: denied {} helper(s) because a Windows batch claude shim cannot carry inline --agents JSON safely: {}",
                    dropped.len(),
                    dropped.join(", ")
                );
                disallowed_tools.extend(deny_rules_for_dropped(&dropped, &log_ctx));
                if base.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(base_json.into()));
            }
            let (packed, overflowed) =
                pack_inline_agents_with_context(&base, &prepared, inline_agents_limit(), str::len);
            if !overflowed.is_empty() {
                tracing::warn!(
                    "{log_ctx}: denied {} helper(s) that exceeded inline --agents limit: {}",
                    overflowed.len(),
                    overflowed.join(", ")
                );
                disallowed_tools.extend(deny_rules_for_dropped(&overflowed, &log_ctx));
            }
            if packed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Value::Object(packed).to_string().into()))
            }
        }
    }
}

fn build_chat_settings(
    config: &SpawnConfig,
    dir: &Path,
    ultracode: bool,
) -> Result<Option<PathBuf>> {
    use crate::agent_helpers::{attach_guard_hook, helper_guard_hook_entry};

    let has_guard = config.chat_guard_policy.is_some() && config.helper_ctl.is_some();
    let has_extra = config
        .extra_settings
        .as_ref()
        .is_some_and(|m| !m.is_empty());
    if config.chat_hooks.is_none() && !has_guard && !has_extra {
        return Ok(None);
    }
    let mut settings = config.extra_settings.clone().unwrap_or_default();
    if ultracode {
        settings.insert("ultracode".into(), Value::Bool(true));
        settings.insert("enableWorkflows".into(), Value::Bool(true));
    }
    if let Some(hooks) = &config.chat_hooks {
        settings.insert("hooks".into(), hooks.clone());
    }
    if let (Some(policy), Some(ctl)) = (&config.chat_guard_policy, config.helper_ctl.as_deref()) {
        let policy_json = serde_json::to_string(policy).unwrap_or_default();
        let policy_path = launch_file(dir, "chat-guard.json", &policy_json)?;
        let hook_entry = helper_guard_hook_entry(ctl, &policy_path, policy);
        attach_guard_hook(&mut settings, hook_entry);
    }
    let text = Value::Object(settings).to_string();
    Ok(Some(launch_file(dir, "settings.json", &text)?))
}

fn remove_launch_dir(dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("could not remove {}: {e}", dir.display());
    }
}

fn movable(tool: &str) -> Option<bool> {
    match tool {
        "Bash" | "PowerShell" => Some(true),
        "Agent" | "Task" => Some(false),
        _ => None,
    }
}

fn own_control(subtype: &str, extra: Value) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    protocol::control_request_json(&id, subtype, extra) + "\n"
}

fn cut_for(wire: &str) -> String {
    own_control(
        "interrupt",
        json!({ "send_now": true, "message_uuid": wire }),
    )
}

fn asking(pending: &StdMutex<HashMap<String, PendingAsk>>) -> HashSet<String> {
    lock(pending)
        .values()
        .filter_map(|ask| ask.tool_use_id.clone())
        .collect()
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct HelperPlanGuard {
    plan_only: bool,
    rules: Vec<AgentRule>,
    disallowed_tools: Vec<String>,
}

const DEFAULT_SUBAGENT_TYPE: &str = "general-purpose";

enum SubagentChain {
    Known(Vec<String>),
    Unknown,
}

enum AskCaller<'a> {
    Main,
    Helper(&'a [String]),
    Unknown,
}

#[derive(Default)]
struct SubagentTracker {
    chains: HashMap<String, SubagentChain>,
    background_tasks: HashSet<String>,
    task_to_parent: HashMap<String, String>,
    subagent_tools: HashMap<String, String>,
    main_tools: HashSet<String>,
}

impl SubagentTracker {
    fn on_assistant(&mut self, blocks: &[Block], parent_id: Option<&str>) {
        for block in blocks {
            if let Block::ToolUse { id, name, input } = block {
                if let Some(pid) = parent_id {
                    self.subagent_tools.insert(id.clone(), pid.to_string());
                } else {
                    self.main_tools.insert(id.clone());
                }
                if matches!(name.as_str(), "Agent" | "Task") {
                    let kind = match input.get("subagent_type") {
                        None | Some(Value::Null) => Some(DEFAULT_SUBAGENT_TYPE),
                        Some(Value::String(s)) => {
                            let trimmed = s.trim();
                            (!trimmed.is_empty()).then_some(trimmed)
                        }
                        Some(_) => None,
                    };
                    let chain = match (kind, parent_id) {
                        (Some(k), None) => SubagentChain::Known(vec![k.to_string()]),
                        (Some(k), Some(pid)) => match self.chains.get(pid) {
                            Some(SubagentChain::Known(parent_chain)) => {
                                let mut full = Vec::with_capacity(parent_chain.len() + 1);
                                full.push(k.to_string());
                                full.extend(parent_chain.iter().cloned());
                                SubagentChain::Known(full)
                            }
                            Some(SubagentChain::Unknown) | None => SubagentChain::Unknown,
                        },
                        (None, _) => SubagentChain::Unknown,
                    };
                    self.chains.insert(id.clone(), chain);
                    if input.get("run_in_background").and_then(Value::as_bool) == Some(true) {
                        self.background_tasks.insert(id.clone());
                    }
                }
            }
        }
    }

    fn on_task_started(&mut self, task_id: &str, tool_use_id: &str) {
        self.background_tasks.insert(tool_use_id.to_string());
        self.chains
            .entry(tool_use_id.to_string())
            .or_insert(SubagentChain::Unknown);
        if !task_id.is_empty() {
            self.task_to_parent
                .insert(task_id.to_string(), tool_use_id.to_string());
        }
    }

    fn on_task_moved(&mut self, task_id: &str) {
        if let Some(pid) = self.task_to_parent.get(task_id).cloned() {
            self.background_tasks.insert(pid);
        }
    }

    fn on_user(&mut self, blocks: &[Block]) {
        for block in blocks {
            if let Block::ToolResult {
                tool_use_id,
                content,
                ..
            } = block
            {
                let is_bg_agent = self.chains.contains_key(tool_use_id)
                    && (self.background_tasks.contains(tool_use_id)
                        || content.contains("agentId")
                        || content.contains("background")
                        || content.contains("Async agent launched"));
                if is_bg_agent {
                    self.background_tasks.insert(tool_use_id.clone());
                } else {
                    self.main_tools.remove(tool_use_id);
                    self.subagent_tools.remove(tool_use_id);
                    self.finish_parent(tool_use_id);
                }
            }
        }
    }

    fn on_task_notification(&mut self, task_id: &str, tool_use_id: Option<&str>) {
        let parent = self
            .task_to_parent
            .remove(task_id)
            .or_else(|| tool_use_id.map(str::to_string));
        if let Some(pid) = parent {
            self.finish_parent(&pid);
        }
    }

    fn on_result(&mut self) {
        self.main_tools.clear();
        let stale: Vec<String> = self
            .chains
            .keys()
            .filter(|id| !self.background_tasks.contains(*id))
            .cloned()
            .collect();
        for id in stale {
            self.finish_parent(&id);
        }
        self.subagent_tools
            .retain(|_, p| self.chains.contains_key(p));
    }

    fn finish_parent(&mut self, parent_id: &str) {
        self.background_tasks.remove(parent_id);
        self.chains.remove(parent_id);
        self.task_to_parent.retain(|_, p| p != parent_id);
    }

    fn parent_for(&self, tool_use_id: Option<&str>, agent_id: Option<&str>) -> Option<&str> {
        tool_use_id
            .and_then(|id| self.subagent_tools.get(id).map(String::as_str))
            .or_else(|| agent_id.and_then(|aid| self.task_to_parent.get(aid).map(String::as_str)))
    }

    fn caller_for(&self, tool_use_id: Option<&str>, agent_id: Option<&str>) -> AskCaller<'_> {
        let parent_id = self.parent_for(tool_use_id, agent_id);
        let maybe_unseen_subagent =
            !self.chains.is_empty() && tool_use_id.is_none_or(|id| !self.main_tools.contains(id));
        if parent_id.is_some() || agent_id.is_some() || maybe_unseen_subagent {
            match parent_id.and_then(|pid| self.chains.get(pid)) {
                Some(SubagentChain::Known(chain)) => AskCaller::Helper(chain),
                Some(SubagentChain::Unknown) | None => AskCaller::Unknown,
            }
        } else {
            AskCaller::Main
        }
    }
}

struct PlanAutoApprove {
    enabled: bool,
    permission_mode: Arc<StdMutex<PermissionMode>>,
    claude_config_dir: Option<PathBuf>,
    cwd: PathBuf,
    managed_settings_files: Vec<PathBuf>,
    disallowed_tools: Vec<String>,
    chat_rules: Vec<AgentRule>,
    helpers: HashMap<String, HelperPlanGuard>,
}

impl PlanAutoApprove {
    fn from_config(
        config: &SpawnConfig,
        disallowed_tools: &[String],
        permission_mode: Arc<StdMutex<PermissionMode>>,
    ) -> Self {
        let helpers = config
            .helper_agents
            .iter()
            .filter_map(|helper| {
                let policy = helper.guard_policy.as_ref();
                let disallowed: Vec<String> = helper
                    .definition
                    .get("disallowedTools")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let plan_only =
                    policy.is_some_and(|p| p.permission_mode == Some(PermissionMode::Plan));
                let rules = policy.map(|p| p.rules.clone()).unwrap_or_default();
                (plan_only || !rules.is_empty() || !disallowed.is_empty()).then(|| {
                    (
                        helper.name.clone(),
                        HelperPlanGuard {
                            plan_only,
                            rules,
                            disallowed_tools: disallowed,
                        },
                    )
                })
            })
            .collect();
        Self {
            enabled: config.has_hyprlayer_mcp,
            permission_mode,
            claude_config_dir: config.claude_config_dir.clone(),
            cwd: config.cwd.clone(),
            managed_settings_files: config.claude_managed_settings_files.clone(),
            disallowed_tools: disallowed_tools.to_vec(),
            chat_rules: config
                .chat_guard_policy
                .as_ref()
                .map(|p| p.rules.clone())
                .unwrap_or_default(),
            helpers,
        }
    }

    fn helper_blocks(&self, helper: &HelperPlanGuard, tool_name: &str, input: &Value) -> bool {
        use crate::agent_protections::{RuleVerdict, claude_rule_matches_tool, evaluate_rules};
        use crate::mcp_tools::READ_TOOLS;

        let is_read_only = tool_name
            .strip_prefix("mcp__hyprlayer__")
            .is_some_and(|rest| READ_TOOLS.contains(&rest));
        (helper.plan_only && !is_read_only)
            || helper
                .disallowed_tools
                .iter()
                .any(|rule| claude_rule_matches_tool(rule, tool_name))
            || matches!(
                evaluate_rules(
                    &helper.rules,
                    tool_name,
                    Some(input),
                    &self.cwd,
                    Some(PermissionMode::Plan),
                ),
                Some(RuleVerdict::Deny(_) | RuleVerdict::Ask(_))
            )
    }

    fn allows(
        &self,
        tool_name: &str,
        input: &Value,
        tool_use_id: Option<&str>,
        agent_id: Option<&str>,
        tracker: &SubagentTracker,
    ) -> bool {
        use crate::agent_protections::{
            RuleVerdict, claude_rule_matches_tool, claude_settings_ask_or_deny_tool, evaluate_rules,
        };
        use crate::mcp_tools::is_hyprlayer_mcp_tool;

        if !self.enabled
            || *lock(&self.permission_mode) != PermissionMode::Plan
            || !is_hyprlayer_mcp_tool(tool_name)
        {
            return false;
        }
        if self
            .disallowed_tools
            .iter()
            .any(|rule| claude_rule_matches_tool(rule, tool_name))
        {
            return false;
        }
        if matches!(
            evaluate_rules(
                &self.chat_rules,
                tool_name,
                Some(input),
                &self.cwd,
                Some(PermissionMode::Plan),
            ),
            Some(RuleVerdict::Deny(_) | RuleVerdict::Ask(_))
        ) {
            return false;
        }
        if !self.helpers.is_empty() {
            match tracker.caller_for(tool_use_id, agent_id) {
                AskCaller::Main => {}
                AskCaller::Unknown => return false,
                AskCaller::Helper(chain) => {
                    if chain.iter().any(|name| {
                        self.helpers
                            .get(name)
                            .is_some_and(|h| self.helper_blocks(h, tool_name, input))
                    }) {
                        return false;
                    }
                }
            }
        }
        !claude_settings_ask_or_deny_tool(
            self.claude_config_dir.as_deref(),
            &self.cwd,
            &self.managed_settings_files,
            tool_name,
        )
    }

    fn has_any_rules(&self) -> bool {
        !self.chat_rules.is_empty() || self.helpers.values().any(|h| !h.rules.is_empty())
    }

    fn rule_forced_ask(
        &self,
        tool_name: &str,
        input: &Value,
        tool_use_id: Option<&str>,
        agent_id: Option<&str>,
        tracker: &SubagentTracker,
    ) -> bool {
        use crate::agent_protections::rule_forced_ask;

        let eval = |rules: &[AgentRule]| {
            !rules.is_empty()
                && rule_forced_ask(
                    rules,
                    tool_name,
                    Some(input),
                    &self.cwd,
                    None,
                    hyprlayer_models::Harness::Claude,
                )
        };
        match tracker.caller_for(tool_use_id, agent_id) {
            AskCaller::Main => eval(&self.chat_rules),
            AskCaller::Helper(chain) => {
                eval(&self.chat_rules)
                    || chain
                        .iter()
                        .any(|name| self.helpers.get(name).is_some_and(|h| eval(&h.rules)))
            }
            AskCaller::Unknown => self.has_any_rules(),
        }
    }
}

pub struct ClaudeDriver {
    session_id: String,
    stdin_tx: mpsc::UnboundedSender<String>,
    events: broadcast::Sender<SessionEvent>,
    control_seq: std::sync::atomic::AtomicU64,
    stderr_ring: Arc<StdMutex<Vec<String>>>,
    kill_flag: Arc<KillFlag>,
    pending_permissions: Arc<StdMutex<HashMap<String, PendingAsk>>>,
    pending_controls: PendingControls,
    pending_mode_switches: Arc<StdMutex<HashMap<String, PermissionMode>>>,
    inbox: Arc<StdMutex<Inbox>>,
    /// The process's cumulative `total_cost_usd` as of its last `result`.
    cost_so_far: Arc<StdMutex<Option<f64>>>,
    budget_cap: Option<f64>,
    rewound: bool,
    killer: crate::process::TreeKiller,
    claude_config_dir: Option<PathBuf>,
    home_dir: Option<PathBuf>,
    cwd: PathBuf,
    reports_context: bool,
}

type PendingControls = Arc<StdMutex<HashMap<String, oneshot::Sender<Value>>>>;

struct ControlReply {
    id: String,
    subtype: &'static str,
    pending: PendingControls,
    reply: oneshot::Receiver<Value>,
}

impl ControlReply {
    async fn within(mut self, timeout: Duration) -> Result<Value> {
        match tokio::time::timeout(timeout, &mut self.reply).await {
            Ok(Ok(payload)) => Ok(payload),
            _ => Err(CoreError::OutputParse {
                program: "claude".into(),
                detail: format!("{} got no reply", self.subtype),
            }),
        }
    }
}

impl Drop for ControlReply {
    fn drop(&mut self) {
        lock(&self.pending).remove(&self.id);
    }
}

impl ClaudeDriver {
    pub fn spawn(config: SpawnConfig) -> Result<(Self, broadcast::Receiver<SessionEvent>)> {
        let launch_dir = config.launch_dir.clone();
        Self::spawn_in(config).inspect_err(|_| remove_launch_dir(&launch_dir))
    }

    fn spawn_in(config: SpawnConfig) -> Result<(Self, broadcast::Receiver<SessionEvent>)> {
        let dir = &config.launch_dir;
        let mut cmd = Command::new(&config.claude_bin);
        cmd.arg("-p")
            .args(["--output-format", "stream-json"])
            .args(["--input-format", "stream-json"])
            .arg("--verbose")
            .arg("--include-partial-messages")
            // WHY: a message from another session or device shows up nowhere else in the stream.
            .arg("--replay-user-messages")
            .args(["--permission-prompt-tool", "stdio"])
            // Without it, a live switch to bypass is refused with `bypass_not_launched`.
            .arg("--allow-dangerously-skip-permissions")
            .args([
                "--permission-mode",
                permission_mode_flag(config.permission_mode),
            ]);

        if let Some(resume) = &config.resume {
            cmd.args(["--resume", resume]);
            if let Some(at) = &config.resume_at {
                cmd.args(["--resume-session-at", at]);
            }
            if config.fork {
                cmd.arg("--fork-session");
            }
        } else {
            cmd.args(["--session-id", &config.session_id]);
        }
        let mut disallowed_tools = config.disallowed_tools.clone();
        let agents_arg = build_agents_arg(&config, dir, &mut disallowed_tools)?;
        if let Some(tools) = &config.tools {
            cmd.args(["--tools", &tools.join(",")]);
        }
        if !config.allowed_tools.is_empty() {
            cmd.args(["--allowedTools", &config.allowed_tools.join(" ")]);
        }
        if !disallowed_tools.is_empty() {
            cmd.args(["--disallowedTools", &disallowed_tools.join(" ")]);
        }
        if config.strict_mcp_config {
            cmd.arg("--strict-mcp-config");
            let mcp = config
                .mcp_config
                .as_deref()
                .unwrap_or(r#"{"mcpServers":{}}"#);
            cmd.arg("--mcp-config")
                .arg(launch_file(dir, "mcp.json", mcp)?);
        } else if let Some(mcp) = &config.mcp_config {
            cmd.arg("--mcp-config")
                .arg(launch_file(dir, "mcp.json", mcp)?);
        }
        if let Some(dir) = &config.plugin_dir {
            cmd.arg("--plugin-dir").arg(dir);
        }
        for dir in &config.add_dirs {
            cmd.arg("--add-dir").arg(dir);
        }
        if let Some(budget) = config.max_budget_usd {
            cmd.args(["--max-budget-usd", &budget.to_string()]);
        }
        if let Some(model) = &config.model {
            cmd.args(["--model", model]);
        }
        let ultracode = config.effort.as_deref() == Some("ultracode");
        let merged_settings = build_chat_settings(&config, dir, ultracode)?;
        if let Some(effort) = &config.effort {
            if ultracode {
                cmd.args(["--effort", "xhigh"]);
                if merged_settings.is_none() {
                    cmd.args(["--settings", r#"{"ultracode":true,"enableWorkflows":true}"#]);
                }
            } else {
                cmd.args(["--effort", effort]);
            }
        }
        if let Some(settings_path) = merged_settings {
            cmd.arg("--settings").arg(settings_path);
        }
        if config.chrome {
            cmd.arg("--chrome");
        }
        if let Some(window) = config.auto_compact_window.filter(|_| {
            config
                .claude_version
                .is_none_or(|v| v >= AUTOCOMPACT_FLAG_MIN)
        }) {
            cmd.args(["--autocompact", &window.to_string()]);
        }
        if let Some(arg) = agents_arg {
            cmd.arg("--agents").arg(arg);
        }
        if let Some(agent) = &config.agent {
            cmd.args(["--agent", agent.name]);
        }
        if config.fresh_system_prompt
            && config
                .claude_version
                .is_none_or(|v| v >= SYSTEM_PROMPT_SNAPSHOT_FLAG_MIN)
        {
            cmd.args(["--system-prompt-snapshot", "off"]);
        }
        if let Some(prompt) = &config.append_system_prompt {
            cmd.arg("--append-system-prompt-file").arg(launch_file(
                dir,
                "append-system-prompt.md",
                prompt,
            )?);
        }

        crate::process::appimage::scrub_tokio(&mut cmd);
        cmd.current_dir(&config.cwd)
            .env("CLAUDE_CODE_ENTRYPOINT", "hyprlayer-app")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        #[cfg(unix)]
        cmd.process_group(0);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = crate::process::spawn_supervised(&mut cmd).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::BinaryMissing {
                    name: "claude".into(),
                }
            } else {
                CoreError::Io(e)
            }
        })?;

        let killer = child.killer();
        let stdin = child.take_stdin().expect("stdin piped");
        let stdout = child.take_stdout().expect("stdout piped");
        let stderr = child.take_stderr().expect("stderr piped");

        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAP);
        let primary_rx = events_tx.subscribe();
        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel::<String>();
        let stderr_ring = Arc::new(StdMutex::new(Vec::<String>::new()));
        let kill_flag = Arc::new(KillFlag::default());
        let pending_permissions = Arc::new(StdMutex::new(HashMap::<String, PendingAsk>::new()));
        let pending_controls = Arc::new(StdMutex::new(
            HashMap::<String, oneshot::Sender<Value>>::new(),
        ));
        let inbox = Arc::new(StdMutex::new(Inbox::default()));
        let cost_so_far = Arc::new(StdMutex::new(None));
        let permission_mode = Arc::new(StdMutex::new(config.permission_mode));
        let pending_mode_switches = Arc::new(StdMutex::new(HashMap::new()));
        let plan_approve =
            PlanAutoApprove::from_config(&config, &disallowed_tools, permission_mode);

        tokio::spawn(write_loop(stdin, stdin_rx));

        tokio::spawn(stderr_loop(stderr, stderr_ring.clone()));

        tokio::spawn(read_and_wait(
            child,
            stdout,
            events_tx.clone(),
            stderr_ring.clone(),
            kill_flag.clone(),
            pending_permissions.clone(),
            pending_controls.clone(),
            pending_mode_switches.clone(),
            inbox.clone(),
            cost_so_far.clone(),
            stdin_tx.downgrade(),
            config.launch_dir.clone(),
            plan_approve,
        ));

        Ok((
            Self {
                session_id: config.session_id,
                stdin_tx,
                events: events_tx,
                control_seq: std::sync::atomic::AtomicU64::new(0),
                stderr_ring,
                kill_flag,
                pending_permissions,
                pending_controls,
                pending_mode_switches,
                inbox,
                cost_so_far,
                budget_cap: config.max_budget_usd,
                rewound: config.rewound,
                killer,
                claude_config_dir: config.claude_config_dir,
                home_dir: config.home_dir,
                cwd: config.cwd,
                reports_context: config
                    .claude_version
                    .is_none_or(|v| v >= CONTEXT_DETAIL_MIN),
            },
            primary_rx,
        ))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.events.subscribe()
    }

    /// Mid-turn, claude takes the message in at its next step, as its own CLI
    /// does; the echo is emitted then, so it lands where the model read it.
    pub fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()> {
        self.send(text, stage, prompt_name, client_message_id, Pace::Queued)
    }

    pub fn send_next_step(&self, message: Message<'_>) -> Result<()> {
        self.send_message(message, Pace::NextStep)
    }

    pub fn send_now(&self, message: Message<'_>) -> Result<()> {
        self.send_message(message, Pace::Now)
    }

    pub fn send_waiting_now(&self) -> Result<()> {
        let mut inbox = lock(&self.inbox);
        let newest = inbox.waiting.iter().rfind(|waiting| waiting.person);
        match newest.map(|waiting| waiting.wire.clone()) {
            Some(newest) => self.arm(&mut inbox, newest),
            None => Ok(()),
        }
    }

    fn send_message(&self, message: Message<'_>, pace: Pace) -> Result<()> {
        let Message {
            text,
            prompt_name,
            client_message_id,
        } = message;
        self.send(text, None, prompt_name, client_message_id, pace)
    }

    fn arm(&self, inbox: &mut Inbox, wire: String) -> Result<()> {
        inbox.armed = Some(wire.clone());
        self.write_due(inbox)?;
        if inbox.armed.is_some() {
            let (inbox, stdin) = (self.inbox.clone(), self.stdin_tx.downgrade());
            tokio::spawn(async move {
                tokio::time::sleep(MOVE_TIMEOUT).await;
                let overdue = {
                    let mut inbox = lock(&inbox);
                    let answers = inbox.lifecycle.is_some();
                    let wire = inbox.armed.take_if(|armed| answers && *armed == wire);
                    if wire.is_some() {
                        inbox.cut = true;
                    }
                    wire
                };
                if let Some((wire, stdin)) = overdue.zip(stdin.upgrade()) {
                    let _ = stdin.send(cut_for(&wire));
                }
            });
        }
        Ok(())
    }

    fn write_due(&self, inbox: &mut Inbox) -> Result<()> {
        inbox
            .due(&asking(&self.pending_permissions))
            .into_iter()
            .try_for_each(|line| self.stdin_tx.send(line).map_err(|_| stdin_closed()))
    }

    fn send(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
        pace: Pace,
    ) -> Result<()> {
        let echo = SessionEvent::UserMessage {
            text: text.to_string(),
            stage: stage.map(str::to_string),
            prompt_name: prompt_name.map(str::to_string),
            client_message_id: client_message_id.map(str::to_string),
            author: None,
            attachments: Vec::new(),
        };
        let mut inbox = lock(&self.inbox);
        let wire = inbox.wire_id(client_message_id);
        let line = protocol::user_turn_json(&self.session_id, text, &wire);
        if inbox.ended {
            return Err(CoreError::SessionNotFound {
                session_id: self.session_id.clone(),
            });
        }
        inbox.own.insert(wire.clone());
        if from_hyprlayer(text) {
            let notice = text.trim().to_string();
            inbox.stop.notices.insert(wire.clone(), notice);
        }
        // Without lifecycle frames nothing would say when claude took it in: it still
        // waits in claude's queue, but echoes now.
        let mid_turn = !inbox.idle();
        let booting = mid_turn && inbox.lifecycle.is_none();
        if mid_turn && inbox.lifecycle != Some(false) {
            inbox.waiting.push(Waiting {
                wire: wire.clone(),
                echo,
                unwritten: booting.then(|| format!("{line}\n")),
                person: pace.is_person(),
                // WHY: claude runs a slash command only once the turn ends, so moving a shell
                // command aside would not get it read any sooner.
                next_step: pace == Pace::NextStep && !text.trim_start().starts_with('/'),
            });
        } else {
            inbox.busy = true;
            inbox.cut = false;
            inbox
                .shown_unread
                .extend(echoed_id(&echo).map(|id| (wire.clone(), id)));
            let _ = self.events.send(echo);
        }
        let written = match booting {
            true => Ok(()),
            false => self.write_line(line),
        };
        if written.is_err() {
            inbox.own.remove(&wire);
            inbox.shown_unread.remove(&wire);
            inbox.take(&wire);
            return written;
        }
        match pace {
            Pace::Now if mid_turn => self.arm(&mut inbox, wire),
            _ => self.write_due(&mut inbox),
        }
    }

    /// Withdraws a message still waiting for claude's next step; false once claude took it in.
    pub async fn cancel_queued_message(&self, client_message_id: &str) -> Result<bool> {
        let wire = {
            let mut inbox = lock(&self.inbox);
            if inbox.withdraw_unwritten(client_message_id) {
                return Ok(true);
            }
            let Some(wire) = inbox.wire_for(client_message_id) else {
                return Ok(false);
            };
            inbox.cancelling.insert(wire.clone());
            wire
        };
        let reply = self
            .control(
                "cancel_async_message",
                json!({ "message_uuid": wire }),
                CANCEL_TIMEOUT,
            )
            .await;
        let cancelled = reply
            .as_ref()
            .ok()
            .and_then(|payload| payload.get("cancelled"))
            .and_then(Value::as_bool)
            == Some(true);
        let mut inbox = lock(&self.inbox);
        if cancelled {
            inbox.take(&wire);
        } else {
            inbox.cancelling.remove(&wire);
        }
        reply.map(|_| cancelled)
    }

    pub fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        let updated_input = self
            .pending_permissions
            .lock()
            .ok()
            .and_then(|mut map| map.remove(request_id))
            .map(|ask| ask.input);
        if updated_input.is_some() {
            let _ = self.events.send(SessionEvent::PermissionResolved {
                request_id: request_id.to_string(),
                allow,
                withdrawn: false,
                by: None,
            });
        }
        self.write_line(protocol::permission_response_json(
            request_id,
            allow,
            updated_input,
            message,
        ))
    }

    pub fn pending_requests(&self) -> Vec<String> {
        self.pending_permissions
            .lock()
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn question_source(&self, request_id: &str) -> Option<String> {
        let pending = lock(&self.pending_permissions);
        let ask = pending.get(request_id).filter(|ask| ask.question)?;
        question_source(&ask.input)
    }

    pub fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        let pending = self
            .pending_permissions
            .lock()
            .ok()
            .and_then(|mut map| map.remove(request_id));
        if pending.is_some() {
            let _ = self.events.send(SessionEvent::QuestionAnswered {
                request_id: request_id.to_string(),
                withdrawn: false,
                by: None,
            });
        }
        let input = pending.map_or_else(|| json!({}), |ask| ask.input);
        self.write_line(protocol::permission_response_json(
            request_id,
            true,
            Some(with_answers(input, &answers)),
            None,
        ))
    }

    pub fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        let taken = {
            let mut map = lock(&self.pending_permissions);
            match map.get(request_id) {
                None => return Ok(AskTaken::NotPending),
                Some(ask) if ask.question != reply.answers_question() => {
                    return Ok(AskTaken::OtherKind);
                }
                Some(_) => map.remove(request_id),
            }
        };
        let input = taken.map_or_else(|| json!({}), |ask| ask.input);
        let (event, line) = match reply {
            AskReply::Permission { allow, message } => (
                SessionEvent::PermissionResolved {
                    request_id: request_id.to_string(),
                    allow,
                    withdrawn: false,
                    by: Some(by),
                },
                protocol::permission_response_json(
                    request_id,
                    allow,
                    Some(input),
                    message.as_deref(),
                ),
            ),
            AskReply::Answers(answers) => (
                SessionEvent::QuestionAnswered {
                    request_id: request_id.to_string(),
                    withdrawn: false,
                    by: Some(by),
                },
                protocol::permission_response_json(
                    request_id,
                    true,
                    Some(with_answers(input, &answers)),
                    None,
                ),
            ),
        };
        let _ = self.events.send(event);
        self.write_line(line).map(|()| AskTaken::Answered)
    }

    pub fn interrupt(&self) -> Result<()> {
        {
            // WHY: a message sent after the interrupt is written is not cut by it, so not read by it.
            let mut inbox = lock(&self.inbox);
            inbox.armed = None;
            self.hook_prompts(&mut inbox)?;
            if inbox.busy {
                inbox.cut = true;
            }
            let id = self.next_control_id();
            self.write_line(protocol::control_request_json(&id, "interrupt", json!({})))?;
            for read in inbox.read_by_stop() {
                let _ = self.events.send(read);
            }
        }
        let asks: Vec<(String, PendingAsk)> = lock(&self.pending_permissions).drain().collect();
        for (request_id, ask) in asks {
            let event = match ask.question {
                true => SessionEvent::QuestionAnswered {
                    request_id: request_id.clone(),
                    withdrawn: true,
                    by: None,
                },
                false => SessionEvent::PermissionResolved {
                    request_id: request_id.clone(),
                    allow: false,
                    withdrawn: true,
                    by: None,
                },
            };
            let _ = self.events.send(event);
            let _ = self.write_line(protocol::permission_response_json(
                &request_id,
                false,
                Some(ask.input),
                None,
            ));
        }
        Ok(())
    }

    pub fn waiting(&self) -> Vec<String> {
        (lock(&self.inbox).waiting.iter())
            .filter_map(|waiting| echoed_id(&waiting.echo))
            .collect()
    }

    pub fn unread_on_show(&self) -> Vec<String> {
        lock(&self.inbox).unread_on_show()
    }

    pub fn stay_stopped(&self) -> Result<()> {
        let mut inbox = lock(&self.inbox);
        inbox.stop.stands = true;
        self.hook_prompts(&mut inbox)
    }

    fn hook_prompts(&self, inbox: &mut Inbox) -> Result<()> {
        inbox.stop.hook().map_or(Ok(()), |line| {
            self.stdin_tx.send(line).map_err(|_| stdin_closed())
        })
    }

    pub fn set_permission_mode(&self, mode: PermissionMode) -> Result<()> {
        let id = self.next_control_id();
        lock(&self.pending_mode_switches).insert(id.clone(), mode);
        let res = self.write_line(protocol::control_request_json(
            &id,
            "set_permission_mode",
            json!({ "mode": permission_mode_flag(mode) }),
        ));
        if res.is_err() {
            lock(&self.pending_mode_switches).remove(&id);
        }
        res
    }

    pub async fn set_remote_control(&self, enabled: bool, name: &str) -> Result<Option<String>> {
        let payload = self
            .control(
                "remote_control",
                json!({ "enabled": enabled, "name": name }),
                REMOTE_CONTROL_TIMEOUT,
            )
            .await?;
        if let Some(error) = payload.get("error").and_then(Value::as_str) {
            return Err(CoreError::OutputParse {
                program: "claude".into(),
                detail: format!("Remote Control: {error}"),
            });
        }
        let url = payload
            .get("session_url")
            .and_then(Value::as_str)
            .map(str::to_string);
        if enabled && url.is_none() {
            return Err(CoreError::OutputParse {
                program: "claude".into(),
                detail: "Remote Control started without a session URL".into(),
            });
        }
        Ok(url)
    }

    pub async fn rewind_to_ordinal(&self, ordinal: usize) -> Result<LiveRewind> {
        let refused = |detail: String| CoreError::OutputParse {
            program: "claude".into(),
            detail,
        };
        let branch = self.branch().await;
        // WHY: claude refuses a target before its last summary only once the turns after it are gone.
        let removed = ordinal
            .checked_sub(1)
            .filter(|kept| *kept > 0)
            .and_then(|kept| branch.get(kept..))
            .filter(|removed| removed.first().is_some_and(|row| !row.summarized))
            .ok_or_else(|| {
                refused(format!(
                    "user turn {ordinal} of {} cannot be rewound in place",
                    branch.len()
                ))
            })?;
        for (at, row) in removed.iter().rev().enumerate() {
            let Ok(outcome) = self.rewind_conversation(&row.uuid).await else {
                return Ok(LiveRewind::Partly);
            };
            if !outcome.rewound {
                let why = outcome.error.as_deref().unwrap_or("unknown");
                if at > 0 {
                    tracing::info!("claude rewound {at} turns, then refused: {why}");
                    return Ok(LiveRewind::Partly);
                }
                return Err(refused(format!(
                    "claude refused rewind_conversation: {why}"
                )));
            }
        }
        Ok(LiveRewind::Done)
    }

    async fn branch(&self) -> Vec<UserRow> {
        let session_id = self.session_id.clone();
        let claude_config_dir = self.claude_config_dir.clone();
        let cwd = self.cwd.clone();
        tokio::task::spawn_blocking(move || {
            transcript_path(&session_id, claude_config_dir.as_deref(), Some(&cwd))
                .map(|file| read_branch(&file))
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    }

    async fn rewind_conversation(&self, target_uuid: &str) -> Result<RewindOutcome> {
        let payload = self
            .control(
                "rewind_conversation",
                json!({
                    "target_message_uuid": target_uuid,
                    "interrupt_if_running": true,
                    "dry_run": false,
                }),
                REWIND_TIMEOUT,
            )
            .await?;
        Ok(RewindOutcome {
            rewound: payload
                .get("rewound")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            error: payload
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    pub fn kill(&self) {
        self.kill_flag.mark_killed();
        self.killer.kill();
    }

    pub fn kill_detached(&self) {
        self.kill_flag.mark_detached();
        self.killer.kill();
    }

    pub fn pid(&self) -> Option<u32> {
        self.killer.pid
    }

    pub fn usage_so_far(&self) -> UsageSoFar {
        UsageSoFar {
            cost_usd: self.cost_so_far.lock().ok().and_then(|cost| *cost),
            thread_tokens: None,
        }
    }

    // WHY: claude answers nothing before it has loaded the conversation, and exits first when it
    // cannot find the row. It is told the mode it has, which changes nothing. False: it is gone.
    pub(crate) async fn took_resume_point(
        &self,
        mode: PermissionMode,
        wait: Duration,
    ) -> Result<bool> {
        let mode = json!({ "mode": permission_mode_flag(mode) });
        if let Ok(mut asked) = self.request("set_permission_mode", mode)
            && let Ok(answer) = tokio::time::timeout(wait, &mut asked.reply).await
        {
            return Ok(answer.is_ok());
        }
        if self.is_gone() {
            return Ok(false);
        }
        tracing::warn!("claude did not say that it took the row to resume at; stopping it");
        let process = self.pid().map(|pid| (pid, Identity::of(pid)));
        self.kill_detached();
        if self.await_gone().await {
            return Ok(false);
        }
        if let Some((pid, identity)) = process {
            force_kill_group(pid, identity);
        }
        match self.await_gone().await {
            true => Ok(false),
            false => Err(CoreError::HarnessStillRunning {
                binary: "claude".into(),
            }),
        }
    }

    fn is_gone(&self) -> bool {
        lock(&self.inbox).gone
    }

    async fn await_gone(&self) -> bool {
        let gone = async {
            while !self.is_gone() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(EXIT_WAIT, gone).await.is_ok()
    }

    pub(crate) fn rewound(&self) -> bool {
        self.rewound
    }

    pub fn budget_cap(&self) -> Option<f64> {
        self.budget_cap
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr_ring
            .lock()
            .map(|r| r.join("\n"))
            .unwrap_or_default()
    }

    /// A control request whose reply carries a payload.
    async fn control(
        &self,
        subtype: &'static str,
        extra: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.request(subtype, extra)?.within(timeout).await
    }

    fn request(&self, subtype: &'static str, extra: Value) -> Result<ControlReply> {
        let id = self.next_control_id();
        let (tx, reply) = oneshot::channel::<Value>();
        lock(&self.pending_controls).insert(id.clone(), tx);
        // WHY: a claude that has exited stays registered a moment longer, and answers nothing.
        if lock(&self.inbox).ended {
            lock(&self.pending_controls).remove(&id);
            return Err(stdin_closed());
        }
        let line = protocol::control_request_json(&id, subtype, extra);
        let reply = ControlReply {
            id,
            subtype,
            pending: self.pending_controls.clone(),
            reply,
        };
        self.write_line(line).map(|()| reply)
    }

    pub fn reports_context(&self) -> bool {
        self.reports_context
    }

    pub fn context_usage(&self) -> Option<ContextReply> {
        if !self.reports_context {
            return None;
        }
        let reply = self
            .request("get_context_usage", json!({ "detail": "full" }))
            .ok()?;
        let (cwd, home) = (self.cwd.clone(), self.home_dir.clone());
        Some(Box::pin(async move {
            let payload = reply.within(CONTEXT_TIMEOUT).await.ok()?;
            let places = Places {
                cwd: &cwd,
                home: home.as_deref(),
            };
            context::breakdown(payload, &places)
        }))
    }

    fn write_line(&self, mut line: String) -> Result<()> {
        line.push('\n');
        self.stdin_tx.send(line).map_err(|_| stdin_closed())
    }

    fn next_control_id(&self) -> String {
        let n = self
            .control_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        format!("app-{}-{n}", self.session_id)
    }
}

fn stdin_closed() -> CoreError {
    CoreError::OutputParse {
        program: "claude".into(),
        detail: "session stdin is closed".into(),
    }
}

async fn write_loop(
    mut stdin: tokio::process::ChildStdin,
    mut rx: mpsc::UnboundedReceiver<String>,
) {
    while let Some(line) = rx.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            break;
        }
    }
}

async fn stderr_loop(stderr: tokio::process::ChildStderr, ring: Arc<StdMutex<Vec<String>>>) {
    let mut lines = BufReader::new(stderr).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(mut ring) = ring.lock() {
            ring.push(line);
            let overflow = ring.len().saturating_sub(STDERR_RING_LINES);
            if overflow > 0 {
                ring.drain(0..overflow);
            }
        }
    }
}

fn with_answers(mut input: Value, answers: &QuestionAnswers) -> Value {
    if let Value::Object(map) = &mut input {
        map.insert("answers".to_string(), json!(answers));
    }
    input
}

struct PendingAsk {
    input: Value,
    question: bool,
    tool_use_id: Option<String>,
}

// Claude Code 2.1.330's texts for a tool that never ran: a rejection (a deny elsewhere, or an
// interrupt), and a rule's or hook's denial.
fn withdrawn_outcome(content: &str, is_error: bool, cut: bool) -> Option<bool> {
    let denied = (!cut && content.contains("The user doesn't want to proceed with this tool use"))
        || (content.contains("Permission to use ") && content.contains(" has been denied"));
    match (is_error, denied) {
        (false, _) => Some(true),
        (true, true) => Some(false),
        (true, false) => None,
    }
}

/// A withdrawn ask's outcome, once its tool result shows one. A question has none to tell unless
/// it ran: answered elsewhere, as over Remote Control.
fn withdrawn_settle(request_id: String, question: bool, allow: bool) -> Option<SessionEvent> {
    match question {
        true => allow.then_some(SessionEvent::QuestionAnswered {
            request_id,
            withdrawn: false,
            by: None,
        }),
        false => Some(SessionEvent::PermissionResolved {
            request_id,
            allow,
            withdrawn: false,
            by: None,
        }),
    }
}

fn asked_questions<'a>(tool_name: &str, input: &'a Value) -> Option<&'a Value> {
    (tool_name == "AskUserQuestion")
        .then(|| input.get("questions"))
        .flatten()
        .filter(|q| q.as_array().is_some_and(|a| !a.is_empty()))
}

fn answered(
    inbox: &mut Inbox,
    lifecycle: bool,
    stdin: &mpsc::WeakUnboundedSender<String>,
    events: &broadcast::Sender<SessionEvent>,
    pending: &StdMutex<HashMap<String, PendingAsk>>,
) {
    let (lines, echoes) = inbox.answers(lifecycle);
    let due = match lines.is_empty() {
        true => Vec::new(),
        false => inbox.due(&asking(pending)),
    };
    if let Some(stdin) = stdin.upgrade() {
        for line in lines.into_iter().chain(due) {
            let _ = stdin.send(line);
        }
    }
    for echo in echoes {
        let _ = events.send(echo);
    }
}

#[expect(clippy::too_many_arguments)]
async fn read_and_wait(
    mut child: crate::process::SupervisedChild,
    stdout: tokio::process::ChildStdout,
    events: broadcast::Sender<SessionEvent>,
    stderr_ring: Arc<StdMutex<Vec<String>>>,
    kill_flag: Arc<KillFlag>,
    pending_permissions: Arc<StdMutex<HashMap<String, PendingAsk>>>,
    pending_controls: PendingControls,
    pending_mode_switches: Arc<StdMutex<HashMap<String, PermissionMode>>>,
    inbox: Arc<StdMutex<Inbox>>,
    cost_so_far: Arc<StdMutex<Option<f64>>>,
    stdin: mpsc::WeakUnboundedSender<String>,
    launch_dir: PathBuf,
    plan_approve: PlanAutoApprove,
) {
    let mut saw_result = false;
    let mut saw_error_result = false;
    let mut model: Option<String> = None;
    let mut sent_window: Option<u32> = None;
    let mut withdrawn_tools: HashMap<String, (String, bool, bool)> = HashMap::new();
    let mut subagents = SubagentTracker::default();
    let mut lines = BufReader::new(stdout).lines();

    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let parsed = protocol::parse_line(&line);
                let read = {
                    let mut inbox = lock(&inbox);
                    inbox.follow(&parsed);
                    inbox.read_by(&parsed)
                };
                for event in read {
                    let _ = events.send(event);
                }
                match &parsed {
                    ParsedLine::Init { model: m, .. } => {
                        model = m.clone();
                        let mut inbox = lock(&inbox);
                        // Every turn opens with one, including those claude starts itself.
                        inbox.busy = true;
                        inbox.cut = false;
                        answered(&mut inbox, false, &stdin, &events, &pending_permissions);
                    }
                    ParsedLine::CommandLifecycle {
                        command_uuid,
                        state,
                        ..
                    } => {
                        let ours = lock(&inbox).frame(command_uuid, state);
                        if let Some(emit) = ours {
                            answered(
                                &mut lock(&inbox),
                                true,
                                &stdin,
                                &events,
                                &pending_permissions,
                            );
                            for event in emit {
                                let _ = events.send(event);
                            }
                            continue;
                        }
                    }
                    ParsedLine::Assistant {
                        blocks, parent_id, ..
                    } => {
                        subagents.on_assistant(blocks, parent_id.as_deref());
                    }
                    ParsedLine::TaskStarted {
                        task_id,
                        tool_use_id,
                    } => {
                        subagents.on_task_started(task_id, tool_use_id);
                    }
                    ParsedLine::TaskNotification {
                        task_id,
                        tool_use_id,
                        ..
                    } => {
                        subagents.on_task_notification(task_id, tool_use_id.as_deref());
                    }
                    ParsedLine::PermissionMode { mode } => {
                        *lock(&plan_approve.permission_mode) = *mode;
                    }
                    ParsedLine::Result {
                        is_error,
                        context_windows,
                        total_cost_usd,
                        ..
                    } => {
                        withdrawn_tools.clear();
                        subagents.on_result();
                        saw_result = true;
                        saw_error_result |= *is_error;
                        if let (Some(cost), Ok(mut so_far)) = (total_cost_usd, cost_so_far.lock()) {
                            *so_far = Some(*cost);
                        }
                        if let Some(tokens) = context_windows
                            .iter()
                            .find(|(m, _)| Some(m) == model.as_ref())
                            .map(|(_, w)| *w)
                            .filter(|w| Some(*w) != sent_window)
                        {
                            sent_window = Some(tokens);
                            let _ = events.send(SessionEvent::ContextWindow { tokens });
                        }
                    }
                    ParsedLine::CanUseTool {
                        request_id,
                        tool_name,
                        input,
                        tool_use_id,
                        agent_id,
                        ..
                    } => {
                        if plan_approve.allows(
                            tool_name,
                            input,
                            tool_use_id.as_deref(),
                            agent_id.as_deref(),
                            &subagents,
                        ) {
                            if let Some(stdin) = stdin.upgrade() {
                                let _ = stdin.send(
                                    protocol::permission_response_json(
                                        request_id,
                                        true,
                                        Some(input.clone()),
                                        None,
                                    ) + "\n",
                                );
                            }
                            continue;
                        }
                        if let Ok(mut map) = pending_permissions.lock() {
                            let question = asked_questions(tool_name, input).is_some();
                            map.insert(
                                request_id.clone(),
                                PendingAsk {
                                    input: input.clone(),
                                    question,
                                    tool_use_id: tool_use_id.clone(),
                                },
                            );
                        }
                    }
                    ParsedLine::TaskMoved { task_id } => {
                        subagents.on_task_moved(task_id);
                        if let Some(event) = lock(&inbox).moved(task_id) {
                            let _ = events.send(event);
                        }
                        continue;
                    }
                    ParsedLine::Elicitation { request_id } => {
                        if let Some(stdin) = stdin.upgrade() {
                            let _ =
                                stdin.send(protocol::elicitation_decline_json(request_id) + "\n");
                        }
                        continue;
                    }
                    ParsedLine::PromptHook { request_id, prompt } => {
                        let reminder = lock(&inbox).stop.reminder(prompt);
                        if let Some(stdin) = stdin.upgrade() {
                            let _ = stdin.send(
                                protocol::prompt_hook_answer_json(request_id, reminder) + "\n",
                            );
                        }
                        continue;
                    }
                    ParsedLine::ControlCancel { request_id } => {
                        let withdrawn = pending_permissions
                            .lock()
                            .ok()
                            .and_then(|mut map| map.remove(request_id));
                        if let Some(ask) = withdrawn {
                            let request_id = request_id.clone();
                            if let Some(tool_use_id) = ask.tool_use_id {
                                let cut = lock(&inbox).cut;
                                withdrawn_tools
                                    .insert(tool_use_id, (request_id.clone(), ask.question, cut));
                            }
                            let _ = events.send(match ask.question {
                                true => SessionEvent::QuestionAnswered {
                                    request_id,
                                    withdrawn: true,
                                    by: None,
                                },
                                false => SessionEvent::PermissionResolved {
                                    request_id,
                                    allow: false,
                                    withdrawn: true,
                                    by: None,
                                },
                            });
                        }
                        continue;
                    }
                    ParsedLine::User {
                        blocks,
                        is_replay,
                        uuid,
                        ..
                    } => {
                        subagents.on_user(blocks);
                        if *is_replay
                            && uuid
                                .as_ref()
                                .is_none_or(|uuid| lock(&inbox).own.contains(uuid))
                        {
                            continue;
                        }
                    }
                    ParsedLine::ControlResponse {
                        request_id,
                        ok,
                        payload,
                    } => {
                        if let Some(mode) = lock(&pending_mode_switches).remove(request_id)
                            && *ok
                        {
                            *lock(&plan_approve.permission_mode) = mode;
                        }
                        if let Ok(mut map) = pending_controls.lock()
                            && let Some(tx) = map.remove(request_id)
                        {
                            let _ = tx.send(payload.clone());
                        }
                        continue;
                    }
                    _ => {}
                }
                if matches!(
                    parsed,
                    ParsedLine::Assistant { .. }
                        | ParsedLine::User { .. }
                        | ParsedLine::TaskStarted { .. }
                        | ParsedLine::CanUseTool { .. }
                ) && let Some(stdin) = stdin.upgrade()
                {
                    let mut inbox = lock(&inbox);
                    for line in inbox.due(&asking(&pending_permissions)) {
                        let _ = stdin.send(line);
                    }
                }
                let always_ask = match &parsed {
                    ParsedLine::CanUseTool {
                        tool_name,
                        input,
                        tool_use_id,
                        agent_id,
                        rule_forced,
                        ..
                    } => {
                        *rule_forced
                            || plan_approve.rule_forced_ask(
                                tool_name,
                                input,
                                tool_use_id.as_deref(),
                                agent_id.as_deref(),
                                &subagents,
                            )
                    }
                    _ => false,
                };
                for event in parsed_to_events_with_ask(parsed, always_ask) {
                    let settled = match &event {
                        SessionEvent::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                            ..
                        } => withdrawn_tools.remove(tool_use_id).and_then(
                            |(request_id, question, cut)| {
                                withdrawn_outcome(content, *is_error, cut)
                                    .and_then(|allow| withdrawn_settle(request_id, question, allow))
                            },
                        ),
                        _ => None,
                    };
                    let _ = events.send(event);
                    if let Some(settled) = settled {
                        let _ = events.send(settled);
                    }
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }

    let dropped: Vec<SessionEvent> = {
        let mut inbox = lock(&inbox);
        inbox.ended = true;
        inbox
            .waiting
            .drain(..)
            .filter_map(|waiting| declined_message(&waiting.echo))
            .collect()
    };
    for declined in dropped {
        let _ = events.send(declined);
    }

    let status = child.wait().await;
    lock(&inbox).gone = true;
    lock(&pending_controls).clear();
    remove_launch_dir(&launch_dir);
    let code = status.as_ref().ok().and_then(|s| s.code());
    let stderr_tail = stderr_ring.lock().map(|r| r.join("\n")).unwrap_or_default();

    let outcome =
        kill_flag
            .outcome()
            .unwrap_or_else(|| match (&status, saw_result, saw_error_result) {
                (Ok(s), true, false) if s.success() => ExitOutcome::Completed,
                (Ok(s), _, _) => crate::process::exit::outcome_from_status(s),
                (Err(_), _, _) => ExitOutcome::SpawnFailed,
            });

    let _ = events.send(SessionEvent::Exited {
        outcome,
        code,
        stderr_tail,
    });
}

pub(crate) fn parsed_to_events(parsed: ParsedLine) -> Vec<SessionEvent> {
    let always_ask = matches!(
        &parsed,
        ParsedLine::CanUseTool {
            rule_forced: true,
            ..
        }
    );
    parsed_to_events_with_ask(parsed, always_ask)
}

fn parsed_to_events_with_ask(parsed: ParsedLine, always_ask: bool) -> Vec<SessionEvent> {
    match parsed {
        ParsedLine::Init {
            claude_session_id,
            model,
            mcp_servers,
            ..
        } => vec![SessionEvent::Init {
            provider_session_id: claude_session_id.unwrap_or_default(),
            model,
            mcp_servers: Some(mcp_servers),
        }],
        ParsedLine::PartialText { text, parent_id } => {
            vec![SessionEvent::PartialText { text, parent_id }]
        }
        ParsedLine::Assistant {
            blocks,
            context_tokens,
            parent_id,
            error,
        } => {
            let auth_failed =
                parent_id.is_none() && error.as_deref() == Some("authentication_failed");
            context_tokens
                .filter(|_| parent_id.is_none())
                .map(|t| SessionEvent::Usage {
                    context_tokens: t,
                    thread_tokens: None,
                })
                .into_iter()
                .chain(
                    blocks
                        .into_iter()
                        .filter_map(|b| block_to_event(b, parent_id.as_deref())),
                )
                .map(|event| match event {
                    SessionEvent::AssistantText {
                        text,
                        parent_id,
                        injected,
                        ..
                    } if auth_failed => SessionEvent::AssistantText {
                        text,
                        parent_id,
                        injected,
                        auth_required: true,
                    },
                    other => other,
                })
                .collect()
        }
        ParsedLine::User {
            is_replay: true,
            uuid,
            origin,
            blocks,
            ..
        } => (origin.zip(uuid))
            .and_then(|(origin, uuid)| taken_in(origin, uuid, blocks))
            .into_iter()
            .collect(),
        ParsedLine::User {
            blocks,
            parent_id,
            is_synthetic,
            ..
        } => blocks
            .into_iter()
            .filter_map(|b| block_to_event(b, parent_id.as_deref()))
            .map(|event| match event {
                SessionEvent::AssistantText {
                    text, parent_id, ..
                } if is_synthetic => SessionEvent::AssistantText {
                    text,
                    parent_id,
                    injected: true,
                    auth_required: false,
                },
                other => other,
            })
            .collect(),
        ParsedLine::CanUseTool {
            request_id,
            tool_name,
            input,
            tool_use_id,
            ..
        } => match asked_questions(&tool_name, &input).cloned() {
            Some(questions) => vec![SessionEvent::QuestionAsk {
                request_id,
                questions: questions_from_value(Some(&questions)),
                subject: question_subject(&input),
            }],
            None => vec![SessionEvent::PermissionAsk {
                request_id,
                tool_name,
                input: input.to_string(),
                tool_use_id,
                always_ask,
            }],
        },
        ParsedLine::Result {
            is_error,
            subtype,
            terminal_reason,
            total_cost_usd,
            num_turns,
            context_tokens,
            ..
        } => vec![SessionEvent::TurnDone {
            cost_usd: total_cost_usd,
            num_turns,
            context_tokens,
            turn_status: Some(
                claude_turn_status(is_error, subtype.as_deref(), terminal_reason.as_deref()).into(),
            ),
            thread_tokens: None,
            cut_by: None,
        }],
        ParsedLine::Compacting { active } => vec![SessionEvent::Compacting { active }],
        // A manual /compact's result carries no usage, so the boundary is the
        // only report of the compacted context.
        ParsedLine::CompactBoundary {
            trigger,
            pre_tokens,
            post_tokens,
        } => std::iter::once(SessionEvent::CompactBoundary {
            trigger,
            pre_tokens,
        })
        .chain(post_tokens.map(|t| SessionEvent::Usage {
            context_tokens: t,
            thread_tokens: None,
        }))
        .collect(),
        ParsedLine::TaskNotification {
            task_id,
            tool_use_id,
            status,
        } => vec![SessionEvent::BackgroundTaskUpdate {
            task_id,
            tool_use_id,
            status,
        }],
        ParsedLine::CommandLifecycle {
            command_uuid,
            state,
            wakeup,
        } => (wakeup && state == "started")
            .then(|| caused(command_uuid, &state, CommandCause::Wakeup))
            .into_iter()
            .collect(),
        ParsedLine::MessageHeld { to } => vec![caused(
            String::new(),
            "held",
            CommandCause::MessageHeld { to },
        )],
        ParsedLine::Unknown { raw } => vec![SessionEvent::ProtocolError {
            detail: "unrecognized stream-json line".into(),
            raw,
        }],
        ParsedLine::PermissionMode { mode } => vec![SessionEvent::PermissionModeChanged { mode }],
        ParsedLine::ControlResponse { .. }
        | ParsedLine::ControlCancel { .. }
        | ParsedLine::Elicitation { .. }
        | ParsedLine::PromptHook { .. } => Vec::new(),
        ParsedLine::System { .. }
        | ParsedLine::TaskStarted { .. }
        | ParsedLine::TaskMoved { .. } => Vec::new(),
    }
}

fn caused(command_uuid: String, state: &str, cause: CommandCause) -> SessionEvent {
    SessionEvent::CommandLifecycle {
        command_uuid,
        state: state.into(),
        cause: Some(cause),
    }
}

fn taken_in(origin: Origin, uuid: String, blocks: Vec<Block>) -> Option<SessionEvent> {
    let text = blocks
        .into_iter()
        .filter_map(|block| match block {
            Block::Text { text } => Some(text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    match origin {
        Origin::Human => (!text.trim().is_empty()).then(|| SessionEvent::UserMessage {
            text,
            stage: None,
            prompt_name: None,
            client_message_id: None,
            author: None,
            attachments: Vec::new(),
        }),
        Origin::Peer {
            name,
            address,
            pid,
            body,
        } => Some(caused(
            uuid,
            "started",
            CommandCause::Message {
                from: name.unwrap_or_else(|| "another Claude session".into()),
                text: body.unwrap_or(text),
                agent_id: None,
                address,
                pid,
            },
        )),
    }
}

// Models send `metadata` as an object or as a JSON string of one.
fn question_source(input: &Value) -> Option<String> {
    let metadata = match input.get("metadata")? {
        Value::String(raw) => serde_json::from_str(raw).ok()?,
        other => other.clone(),
    };
    metadata.get("source")?.as_str().map(str::to_string)
}

fn question_subject(input: &Value) -> Option<QuestionSubject> {
    let source = question_source(input)?;
    let (kind, id) = source.split_once(':')?;
    let workstream_id = id.trim();
    (kind.trim() == "workstream" && !workstream_id.is_empty()).then(|| QuestionSubject {
        workstream_id: workstream_id.to_string(),
        archive: false,
    })
}

fn claude_turn_status(
    is_error: bool,
    subtype: Option<&str>,
    terminal: Option<&str>,
) -> &'static str {
    match (subtype, terminal) {
        // A stop mid-tool ends on `aborted_tools`, with `is_error` set.
        (_, Some("aborted_streaming" | "aborted_tools")) => "interrupted",
        (Some("error_max_budget_usd"), _) => "budget_exhausted",
        _ if is_error => "failed",
        _ => "completed",
    }
}

pub(crate) fn block_to_event(block: Block, parent_id: Option<&str>) -> Option<SessionEvent> {
    let parent_id = parent_id.map(str::to_string);
    match block {
        Block::Text { text } => Some(SessionEvent::AssistantText {
            text,
            parent_id,
            injected: false,
            auth_required: false,
        }),
        Block::Thinking { text } => Some(SessionEvent::Thinking { text, parent_id }),
        Block::ToolUse { id, name, input } => Some(SessionEvent::ToolUse {
            id,
            name,
            input: input.to_string(),
            parent_id,
        }),
        Block::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => Some(SessionEvent::ToolResult {
            tool_use_id,
            content,
            is_error,
            parent_id,
        }),
        Block::Other { .. } => None,
    }
}

/// Prefers the copy under `cwd`'s project key: claude appends there, and a
/// restore to a new path leaves a stale copy under the old key.
pub(crate) fn transcript_path(
    session_id: &str,
    claude_config_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let projects = claude_config_dir?.join("projects");
    let filename = format!("{session_id}.jsonl");
    if let Some(cwd) = cwd {
        let keyed = keyed_transcript(&projects, cwd, &filename);
        if keyed.is_file() {
            return Some(keyed);
        }
    }
    for entry in std::fs::read_dir(&projects).ok()?.flatten() {
        let candidate = entry.path().join(&filename);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn read_branch(file: &Path) -> Vec<UserRow> {
    let kept = std::fs::read(file).unwrap_or_default();
    history::branch(&String::from_utf8_lossy(&kept))
}

pub(crate) fn start(
    session_id: &str,
    claude_config_dir: &Path,
    cwd: &Path,
    rewinds: &Rewinds,
) -> Start {
    let branch = transcript_path(session_id, Some(claude_config_dir), Some(cwd))
        .map(|file| read_branch(&file))
        .unwrap_or_default();
    history::start(&branch, rewinds)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Leftover {
    None,
    Unread(PathBuf),
    Read,
}

pub(crate) fn leftover(session_id: &str, claude_config_dir: &Path, cwd: &Path) -> Leftover {
    let Some(file) = transcript_path(session_id, Some(claude_config_dir), Some(cwd)) else {
        return Leftover::None;
    };
    let kept = std::fs::read(&file).unwrap_or_default();
    match history::user_rows(&String::from_utf8_lossy(&kept)).is_empty() {
        true => Leftover::Unread(file),
        false => Leftover::Read,
    }
}

fn keyed_transcript(projects: &Path, cwd: &Path, filename: &str) -> PathBuf {
    projects
        .join(super::memory::project_key(&super::memory::canonical(cwd)))
        .join(filename)
}

/// Copies a session's transcript under `cwd`'s project key, where
/// `claude --resume` looks for it; returns whether anything was copied.
pub fn relocate_transcript(
    claude_config_dir: &Path,
    session_id: &str,
    cwd: &Path,
) -> std::io::Result<bool> {
    let projects = claude_config_dir.join("projects");
    let dest = keyed_transcript(&projects, cwd, &format!("{session_id}.jsonl"));
    if dest.exists() {
        return Ok(false);
    }
    let Some(source) = transcript_path(session_id, Some(claude_config_dir), None) else {
        return Ok(false);
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(source, &dest)?;
    Ok(true)
}

pub(crate) fn messages_read(
    session_id: &str,
    claude_config_dir: &Path,
    cwd: &Path,
    ids: &[String],
) -> HashSet<String> {
    use std::io::BufRead as _;
    let wanted: HashSet<&str> = ids
        .iter()
        .map(String::as_str)
        .filter(|id| !id.is_empty())
        .collect();
    if wanted.is_empty() {
        return HashSet::new();
    }
    let Some(file) = transcript_path(session_id, Some(claude_config_dir), Some(cwd))
        .and_then(|path| std::fs::File::open(path).ok())
    else {
        return HashSet::new();
    };
    let mut reader = std::io::BufReader::new(file);
    let mut buf = Vec::new();
    let mut found = HashSet::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        if !wanted.iter().any(|id| line.contains(id)) {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = match row.get("type").and_then(Value::as_str) {
            Some("user") => row.get("uuid"),
            Some("attachment") => row.pointer("/attachment/source_uuid"),
            _ => None,
        };
        if let Some(id) = id.and_then(Value::as_str).filter(|id| wanted.contains(id)) {
            found.insert(id.to_string());
            if found.len() == wanted.len() {
                break;
            }
        }
    }
    found
}

impl AgentDriver for ClaudeDriver {
    fn rewound(&self) -> bool {
        self.rewound()
    }
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.subscribe()
    }
    fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()> {
        self.send_user_turn(text, stage, prompt_name, client_message_id)
    }
    fn cancel_queued_message<'a>(
        &'a self,
        client_message_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(self.cancel_queued_message(client_message_id))
    }
    fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        self.respond_permission(request_id, allow, message)
    }
    fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        self.answer_question(request_id, answers)
    }
    fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        self.reply_as(request_id, reply, by)
    }
    fn pending_requests(&self) -> Option<Vec<String>> {
        Some(self.pending_requests())
    }
    fn question_source(&self, request_id: &str) -> Option<String> {
        self.question_source(request_id)
    }
    fn interrupt(&self) -> Result<()> {
        self.interrupt()
    }
    fn stay_stopped(&self) -> Result<()> {
        self.stay_stopped()
    }
    fn tells_reads(&self) -> bool {
        true
    }
    fn waiting(&self) -> Vec<String> {
        self.waiting()
    }
    fn unread_on_show(&self) -> Vec<String> {
        self.unread_on_show()
    }
    fn has_silent_turn(&self, after_init: bool) -> bool {
        after_init
    }
    fn reports_context(&self) -> bool {
        self.reports_context()
    }
    fn context_usage(&self) -> Option<ContextReply> {
        self.context_usage()
    }
    fn usage_so_far(&self) -> UsageSoFar {
        self.usage_so_far()
    }
    fn budget_cap(&self) -> Option<f64> {
        self.budget_cap()
    }
    fn set_permission_mode<'a>(
        &'a self,
        mode: PermissionMode,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(std::future::ready(self.set_permission_mode(mode)))
    }
    fn send_next_step(&self, message: Message<'_>) -> Result<()> {
        self.send_next_step(message)
    }
    fn send_now(&self, message: Message<'_>) -> Result<()> {
        self.send_now(message)
    }
    fn send_waiting_now(&self) -> Result<()> {
        self.send_waiting_now()
    }
    fn rewind_to_ordinal<'a>(
        &'a self,
        ordinal: usize,
    ) -> Pin<Box<dyn Future<Output = Result<LiveRewind>> + Send + 'a>> {
        Box::pin(self.rewind_to_ordinal(ordinal))
    }
    fn set_remote_control<'a>(
        &'a self,
        enabled: bool,
        name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>>> + Send + 'a>> {
        Box::pin(self.set_remote_control(enabled, name))
    }
    fn kill(&self) {
        self.kill()
    }
    fn kill_detached(&self) {
        self.kill_detached()
    }
    fn pid(&self) -> Option<u32> {
        self.pid()
    }
}
