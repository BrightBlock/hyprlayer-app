//! Server-launched PTY agents: hook signals folded into state, broadcast as `PtyAgentChanged`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hyprlayer_models::{
    AgentCaller, AgentSignal, AgentStatusReport, AgentTask, PermissionMode, PlanStep, PtyAgent,
    PtyAgentState, PtyAgentStatus, RuntimeEvent, TaskProgress, UiRequest,
};
use tokio::sync::broadcast;

use super::claude_tasks::ClaudeTaskTail;
use super::codex_remote::CodexRemote;
use super::links::AgentLinks;
use super::pty_controls::{codex_ready, footer_mode, ready};
use super::rollout::RolloutTail;
use super::TokenGuard;
use crate::codex::protocol::plan_events;
use crate::runtime::terminal_registry::TerminalRegistry;
use crate::store::{now_ms, Db, PtyAgentRow, PtyAgentSync};
use crate::task_list::EventFold;
use crate::terminal::screen::Screen;
use crate::terminal::{PtySession, RingReader};

pub(crate) const CLAUDE_ENGINE: &str = "claude-code";
const CODEX_ENGINE: &str = "codex";
/// How long a resumed embedded codex gets to show its composer, past an update or hook prompt.
const COMPOSER_WAIT: Duration = Duration::from_secs(600);
const COMPOSER_POLL: Duration = Duration::from_millis(250);
pub(crate) const ANTIGRAVITY_ENGINE: &str = "antigravity";
pub(crate) const OPENCODE_ENGINE: &str = "opencode";

/// The engines a launch can hook, so that they report their turns, asks and sessions.
pub(crate) fn hookable(engine_id: &str) -> bool {
    [
        CLAUDE_ENGINE,
        CODEX_ENGINE,
        ANTIGRAVITY_ENGINE,
        OPENCODE_ENGINE,
    ]
    .contains(&engine_id)
}
pub const LAST_REPLY_BYTES: usize = 4 * 1024;
const ACTIVITY_THROTTLE: Duration = Duration::from_millis(500);
const CONTEXT_SAVE_THROTTLE: Duration = Duration::from_secs(15);
const SETTLE_QUIET: Duration = Duration::from_secs(2);
const SETTLE_GIVE_UP: Duration = Duration::from_secs(30);
/// Title model calls per terminal, so a broken one isn't called on every prompt.
const TITLE_TRIES: u8 = 3;
/// claude runs its statusLine just before it paints the footer, so a report follows the screen this long.
const FOOTER_FOLLOW: Duration = Duration::from_millis(1500);
/// One screen read per burst: claude streams a repaint over many writes.
const FOOTER_COALESCE: Duration = Duration::from_millis(100);
const FLUSH_WAIT: Duration = Duration::from_secs(2);
const APP_SERVER_GRACE: Duration = Duration::from_secs(2);

pub(crate) struct PtyLaunchEntry {
    pub agent: PtyAgent,
    pub session: Arc<PtySession>,
    pub token: Option<TokenGuard>,
    pub remote: Option<Arc<CodexRemote>>,
    /// What the next server needs to resume it; `None` for a launch it never resumes.
    pub record: Option<PtyAgentRow>,
    /// A restart resume whose nudge hasn't started a turn yet, so it still counts as working.
    pub nudge_owed: bool,
    /// True when the launch enforced its requested permission mode (hooked claude/codex, or
    /// Antigravity with injected `--settings`).
    pub mode_held: bool,
    /// Pre-restart background task ids already dead before this process started.
    pub dead_task_ids: HashSet<String>,
    /// Incremental Claude transcript reader, seeded at EOF on resume.
    pub claude_tasks: Option<ClaudeTaskTail>,
}

/// What a launch's codex supports.
#[derive(Clone, Copy)]
pub(crate) struct CodexGate {
    pub hooks: bool,
    /// Its TUI can run over an app-server hyprlayer starts (`--remote`, `app-server --listen`).
    // Only a unix launch reads it.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub remote: bool,
}

struct Entry {
    agent: PtyAgent,
    session: Arc<PtySession>,
    /// Every signal bumps it, so a settle can tell one arrived after the input that armed it.
    signals: u64,
    /// Bumps when a new turn starts, so a queued turn-end notice can tell the child moved on.
    turn: u64,
    /// Bumps each time it starts asking, so a queued ask notice can tell its ask was answered.
    ask: u64,
    /// The last reply whole; `agent.last_reply` holds it cut to `LAST_REPLY_BYTES`.
    reply: Option<String>,
    /// The tools whose asks are open, so only one of their own `PostToolUse`s ends an ask.
    asks: Vec<ToolKey>,
    /// `Some` while a settle task runs; each input re-arms it rather than spawning another.
    settle: Option<SettleArm>,
    emitted_at: Option<Instant>,
    trailing: bool,
    /// An agent's paste the hooks haven't acknowledged yet; until then the agent reads as working.
    prompt_owed_until: Option<Instant>,
    /// claude is at a prompt it shows before its session starts, as its folder-trust one.
    startup_prompt: bool,
    /// While a title is being generated, so a later prompt doesn't start a second.
    title_busy: bool,
    title_tries: u8,
    /// Shared with the blocking reader, which holds it for the whole read so reads stay in order.
    rollout: Arc<Mutex<RolloutTail>>,
    /// Hooked claude only: incremental background-task reader over the session `.jsonl`.
    claude_tasks: Arc<Mutex<ClaudeTaskTail>>,
    /// Live background tasks started by this process that have not completed yet.
    pending_tasks: Vec<AgentTask>,
    /// Pre-restart background task ids that died with an earlier process and must never resurface.
    /// `screen:*` ids are dropped once the resumed agent runs a new turn so a re-run task counts.
    dead_task_ids: HashSet<String>,
    /// Task ids already seen completed/stopped in this session so a late `task_started` ignores them.
    finished_task_ids: HashSet<String>,
    /// Last time a status context change was persisted to SQLite (context-only writes are throttled).
    context_saved_at: Option<Instant>,
    /// Hooked claude only: what the change driver reads.
    screen: Option<Arc<Screen>>,
    /// A hooked codex with no app-server, which would report an answered approval and a resumed
    /// thread loaded: the settle and the resume watch read its composer instead.
    codex_screen: Option<Arc<Screen>>,
    /// Held by an agent's message or a change from the bar, so their keystrokes never interleave.
    input: Arc<tokio::sync::Mutex<()>>,
    /// Until when a footer follower reads the screen; each report extends it rather than spawning another.
    footer_watch: Option<Instant>,
    /// While set, `PreModelSwitch` lets claude switch without its "Switch model?" dialog.
    switch_pending: bool,
    /// The model a `PostModelSwitch` named while a switch was pending; plan mode's own switch
    /// follows it at once, so the status alone can't confirm it.
    switched_to: Option<String>,
    /// The app-server a PTY codex runs over; its API, not the hooks or rollout, reports the settings.
    remote: Option<Arc<CodexRemote>>,
    /// A slash command claude would take in mid-turn as plain text, and the messages sent after it.
    held: VecDeque<String>,
    draining: bool,
    /// What the store last holds for it; `None` when it isn't stored.
    saved: Option<PtyAgentSync>,
    nudge_owed: bool,
    mode_held: bool,
    /// True when `provider_session_id` came from fallback brain capture rather than the agent's
    /// own launch flags, hooks, or statusLine, so an authoritative report can override it.
    session_id_captured: bool,
    /// Held only to revoke on drop, when the entry goes.
    _token: Option<TokenGuard>,
}

/// A tool call as its hooks name it: `PermissionRequest` carries no tool-use id to match on.
type ToolKey = (String, Option<String>);

#[derive(Clone, Copy)]
struct SettleArm {
    signals: u64,
    at: Instant,
}

pub struct PtyAgents {
    entries: Mutex<HashMap<String, Entry>>,
    /// Whether a codex runs over an app-server, by command and version.
    codex_remotes: Mutex<HashMap<(String, [u64; 3]), bool>>,
    events: broadcast::Sender<RuntimeEvent>,
    terminals: Arc<TerminalRegistry>,
    links: Arc<AgentLinks>,
    launch_root: PathBuf,
    store: PtyStore,
    /// Stopped `(terminal_id, provider_session_id)` pairs whose transcript held no reply,
    /// so repeated `list_stopped_pty_agents` calls skip re-scanning disk until resumed.
    empty_reply_cache: Mutex<HashSet<(String, String)>>,
    /// Set once the server stops: exits after it are the server's, so their rows stay to resume.
    stopping: AtomicBool,
    /// Stored agents ended on purpose, newest last, so a later message says why it can't resume.
    ended: Mutex<VecDeque<(String, Ended)>>,
}

/// Remembered per server run; a restart forgets them.
const ENDED_KEPT: usize = 256;

/// Why a stored agent's row was dropped, so nothing resumes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// Its tab was closed, or its spawner killed it.
    Closed,
    /// A new launch resumed its conversation.
    Superseded,
}

impl Ended {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Ended::Closed => "was closed (its tab was closed or it was killed)",
            Ended::Superseded => "was replaced by a new launch resuming its conversation",
        }
    }
}

/// One launch as the agent-control verbs see it, unhooked ones included.
pub(crate) struct PtySnapshot {
    pub agent: PtyAgent,
    /// Bumps on every hook signal, so a wait can tell a quiet agent from one still reporting.
    pub signals: u64,
    /// Bumps when a new turn starts.
    pub turn: u64,
    /// Bumps each time it starts asking.
    pub ask: u64,
    /// The last reply whole, where `agent.last_reply` may be cut.
    pub reply: Option<String>,
    pub prompt_owed: bool,
    /// The tools whose asks are open, oldest first.
    pub asks: Vec<String>,
    pub session: Arc<PtySession>,
    pub screen: Option<Arc<Screen>>,
    pub input: Arc<tokio::sync::Mutex<()>>,
    pub remote: Option<Arc<CodexRemote>>,
    pub mode_held: bool,
}

impl PtyAgents {
    /// Prunes the launch dirs, and the app-servers and sockets, a crashed server left; call only
    /// while holding the profile lock.
    pub(crate) fn new(
        app_data_dir: &Path,
        runtime_dir: Option<&Path>,
        events: broadcast::Sender<RuntimeEvent>,
        terminals: Arc<TerminalRegistry>,
        links: Arc<AgentLinks>,
        db: Arc<Db>,
    ) -> Self {
        let launch_root = app_data_dir.join("agent-control").join("launch");
        if let Err(e) = std::fs::remove_dir_all(&launch_root) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("could not prune {}: {e}", launch_root.display());
            }
        }
        if let Some(dir) = runtime_dir {
            prune_app_servers(dir);
        }
        Self {
            entries: Mutex::new(HashMap::new()),
            codex_remotes: Mutex::new(HashMap::new()),
            events,
            terminals,
            links,
            launch_root,
            store: PtyStore::spawn(db),
            empty_reply_cache: Mutex::new(HashSet::new()),
            stopping: AtomicBool::new(false),
            ended: Mutex::new(VecDeque::new()),
        }
    }

    pub(crate) fn mark_ended(&self, terminal_id: &str, why: Ended) {
        let mut ended = lock(&self.ended);
        ended.retain(|(id, _)| id != terminal_id);
        ended.push_back((terminal_id.to_string(), why));
        let over = ended.len().saturating_sub(ENDED_KEPT);
        ended.drain(..over);
    }

    pub(crate) fn ended(&self, terminal_id: &str) -> Option<Ended> {
        lock(&self.ended)
            .iter()
            .find(|(id, _)| id == terminal_id)
            .map(|(_, why)| *why)
    }

    pub(crate) fn is_empty_reply_cached(&self, terminal_id: &str, session_id: &str) -> bool {
        lock(&self.empty_reply_cache).contains(&(terminal_id.to_string(), session_id.to_string()))
    }

    pub(crate) fn cache_empty_reply(&self, terminal_id: String, session_id: String) {
        lock(&self.empty_reply_cache).insert((terminal_id, session_id));
    }

    fn clear_empty_reply_cache(&self, terminal_id: &str) {
        lock(&self.empty_reply_cache).retain(|(tid, _)| tid != terminal_id);
    }

    /// Before shutdown kills the PTYs: their exits keep their rows, and every queued write lands.
    pub(crate) fn server_stopping(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        {
            let mut entries = lock(&self.entries);
            for entry in entries.values_mut() {
                self.save_entry(entry, true);
            }
        }
        self.store.flush();
    }

    /// The tab was closed: no server resumes it, running or not.
    pub(crate) fn forget(&self, terminal_id: &str) {
        self.clear_empty_reply_cache(terminal_id);
        self.store.send(StoreOp::Delete(terminal_id.to_string()));
        self.links.unlink(terminal_id);
    }

    /// Waits for the queued writes, so a read after it sees them.
    pub(crate) fn flush_store(&self) {
        self.store.flush();
    }

    /// Writes `<launch dir>/<name>` readable by this user only; the exit watcher deletes the dir.
    pub(crate) fn write_launch_file(
        &self,
        terminal_id: &str,
        name: &str,
        contents: &[u8],
    ) -> std::io::Result<PathBuf> {
        self.write_launch_subpath(terminal_id, Path::new(name), contents)
    }

    /// Writes `<launch dir>/<rel>` readable by this user only, creating any nested directories.
    pub(crate) fn write_launch_subpath(
        &self,
        terminal_id: &str,
        rel: &Path,
        contents: &[u8],
    ) -> std::io::Result<PathBuf> {
        let path = self.launch_root.join(terminal_id).join(rel);
        let dir = path.parent().expect("launch subpath has a parent");
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            builder.mode(0o700);
            options.mode(0o600);
        }
        builder.create(dir)?;
        std::io::Write::write_all(&mut options.open(&path)?, contents)?;
        Ok(path)
    }

    /// A fresh dir under the launch root, so a relaunch never shares one with the exit it follows.
    pub(crate) fn chat_launch_dir(&self) -> PathBuf {
        self.launch_root
            .join(format!("chat-{}", uuid::Uuid::new_v4()))
    }

    pub(crate) fn remove_launch_dir(&self, terminal_id: &str) {
        let dir = self.launch_root.join(terminal_id);
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("could not remove {}: {e}", dir.display());
            }
        }
    }

    pub(crate) fn codex_remote(&self, command: &str, version: [u64; 3]) -> Option<bool> {
        lock(&self.codex_remotes)
            .get(&(command.to_string(), version))
            .copied()
    }

    pub(crate) fn set_codex_remote(&self, command: &str, version: [u64; 3], remote: bool) {
        lock(&self.codex_remotes).insert((command.to_string(), version), remote);
    }

    /// Tracks the launch until its PTY exits, then revokes its token and drops the terminal.
    pub(crate) fn register(self: &Arc<Self>, launch: PtyLaunchEntry) {
        let PtyLaunchEntry {
            mut agent,
            session,
            token,
            remote,
            record,
            nudge_owed,
            mode_held,
            dead_task_ids,
            claude_tasks,
        } = launch;
        let screen = (agent.hooked && agent.engine_id == CLAUDE_ENGINE).then(|| session.screen());
        let codex_screen = (agent.hooked && agent.engine_id == CODEX_ENGINE && remote.is_none())
            .then(|| session.screen());
        agent.status.controllable = screen.is_some() || remote.is_some();
        let terminal_id = agent.terminal_id.clone();
        self.clear_empty_reply_cache(&terminal_id);
        let mut reader = session.subscribe();
        let saved = record.map(|row| {
            let saved = PtyAgentSync {
                provider_session_id: row.provider_session_id.clone(),
                title: row.title.clone(),
                untitled: false,
                working: row.working,
                turn_done: false,
                last_reply: row.last_reply.clone(),
                last_reply_stale: row.last_reply_stale,
                status: Some(persisted_status(&row.status)),
                pending_tasks: row.pending_tasks.clone(),
                tasks: row.tasks.clone(),
            };
            self.store.send(StoreOp::Upsert(Box::new(row)));
            saved
        });
        {
            let mut entries = lock(&self.entries);
            let entry = entries.entry(terminal_id.clone()).or_insert(Entry {
                agent,
                session,
                signals: 0,
                turn: 0,
                ask: 0,
                reply: None,
                asks: Vec::new(),
                settle: None,
                emitted_at: None,
                trailing: false,
                prompt_owed_until: None,
                startup_prompt: false,
                title_busy: false,
                title_tries: 0,
                rollout: Arc::default(),
                claude_tasks: Arc::new(Mutex::new(claude_tasks.unwrap_or_default())),
                pending_tasks: Vec::new(),
                dead_task_ids,
                finished_task_ids: HashSet::new(),
                context_saved_at: None,
                screen,
                codex_screen,
                input: Arc::default(),
                footer_watch: None,
                switch_pending: false,
                switched_to: None,
                remote,
                held: VecDeque::new(),
                draining: false,
                saved,
                nudge_owed,
                mode_held,
                session_id_captured: false,
                _token: token,
            });
            self.emit(entry);
        }
        let agents = self.clone();
        tokio::spawn(async move {
            while reader.skip().await {}
            agents.release(&terminal_id);
            agents.terminals.remove(&terminal_id).await;
        });
    }

    /// Marks the agent exited and frees its app-server, lineage, token and launch dir; idempotent.
    pub(crate) fn release(&self, terminal_id: &str) {
        // Only a registered id reaches the filesystem: `close` passes the client's string.
        let Some(mut entry) = lock(&self.entries).remove(terminal_id) else {
            return;
        };
        if let Some(remote) = &entry.remote {
            remote.stop();
        }
        if entry.agent.state != PtyAgentState::Exited {
            entry.agent.state = PtyAgentState::Exited;
            self.emit(&mut entry);
        }
        self.remove_launch_dir(terminal_id);
        // A server's own stop leaves the row and the lineage for the next one to resume.
        if self.stopping.load(Ordering::SeqCst) {
            return;
        }
        if entry.saved.is_some() {
            self.store.send(StoreOp::Delete(terminal_id.to_string()));
        }
        self.links.unlink(terminal_id);
    }

    /// Hooked agents, and unhooked ones an agent spawned so a desktop can still adopt them.
    pub fn list(&self, workstream_id: Option<&str>) -> Vec<PtyAgent> {
        let now = Instant::now();
        lock(&self.entries)
            .values()
            .filter(|e| e.agent.hooked || e.agent.spawned_by.is_some())
            .filter(|e| workstream_id.is_none_or(|ws| e.agent.workstream_id == ws))
            .map(|e| {
                let mut agent = e.agent.clone();
                if e.prompt_owed_until.is_some_and(|until| now < until)
                    && agent.last_reply.is_some()
                {
                    agent.last_reply_stale = true;
                }
                agent
            })
            .collect()
    }

    pub(crate) fn snapshot(&self, terminal_id: &str) -> Option<PtySnapshot> {
        lock(&self.entries).get(terminal_id).map(|e| {
            let prompt_owed = e
                .prompt_owed_until
                .is_some_and(|until| Instant::now() < until);
            let mut agent = e.agent.clone();
            if prompt_owed && agent.last_reply.is_some() {
                agent.last_reply_stale = true;
            }
            PtySnapshot {
                agent,
                signals: e.signals,
                turn: e.turn,
                ask: e.ask,
                reply: e.reply.clone().or_else(|| e.agent.last_reply.clone()),
                prompt_owed,
                asks: e.asks.iter().map(|(tool, _)| tool.clone()).collect(),
                session: e.session.clone(),
                screen: e.screen.clone(),
                input: e.input.clone(),
                remote: e.remote.clone(),
                mode_held: e.mode_held,
            }
        })
    }

    /// A codex app-server's report, folded like a hook's.
    #[cfg(unix)]
    pub(crate) fn fold_remote_status(
        self: &Arc<Self>,
        terminal_id: &str,
        change: impl FnOnce(&mut hyprlayer_models::PtyAgentStatus),
    ) {
        let mut entries = lock(&self.entries);
        if let Some(entry) = entries.get_mut(terminal_id) {
            let before = entry.agent.clone();
            change(&mut entry.agent.status);
            self.publish(entry, terminal_id, &before);
        }
    }

    /// Kills the PTY; its exit watcher then marks the agent exited and cleans up.
    #[cfg(unix)]
    pub(crate) fn end_terminal(&self, terminal_id: &str) {
        let session = lock(&self.entries)
            .get(terminal_id)
            .map(|e| e.session.clone());
        if let Some(session) = session {
            session.kill();
        }
    }

    /// For shutdown, which doesn't wait for the exit watchers: one that ignores `SIGTERM` is
    /// killed, so the next server's resume of its thread finds no app-server still holding it.
    pub(crate) fn stop_app_servers(&self) {
        let remotes: Vec<Arc<CodexRemote>> = lock(&self.entries)
            .values()
            .filter_map(|e| e.remote.clone())
            .collect();
        for remote in &remotes {
            remote.stop();
        }
        let deadline = Instant::now() + APP_SERVER_GRACE;
        while remotes.iter().any(|r| r.running()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        for remote in remotes.iter().filter(|r| r.running()) {
            remote.kill_now();
        }
    }

    pub(crate) fn set_switch_pending(&self, terminal_id: &str, pending: bool) {
        if let Some(entry) = lock(&self.entries).get_mut(terminal_id) {
            entry.switch_pending = pending;
            if pending {
                entry.switched_to = None;
            }
        }
    }

    pub(crate) fn switched_to(&self, terminal_id: &str) -> Option<String> {
        lock(&self.entries)
            .get(terminal_id)
            .and_then(|e| e.switched_to.clone())
    }

    pub(crate) fn switch_pending(&self, terminal_id: &str) -> bool {
        lock(&self.entries)
            .get(terminal_id)
            .is_some_and(|e| e.switch_pending)
    }

    pub(crate) fn reparent(&self, from: &AgentCaller, to: &AgentCaller) {
        lock(&self.entries)
            .values_mut()
            .filter(|entry| entry.agent.spawned_by.as_ref() == Some(from))
            .for_each(|entry| entry.agent.spawned_by = Some(to.clone()));
    }

    pub(crate) fn permission_mode(&self, terminal_id: &str) -> Option<PermissionMode> {
        lock(&self.entries)
            .get(terminal_id)?
            .agent
            .status
            .permission_mode
            .as_deref()
            .and_then(PermissionMode::try_parse)
    }

    /// A mode the change driver read off claude's footer; no hook reports a shift+tab.
    pub(crate) fn set_permission_mode(self: &Arc<Self>, terminal_id: &str, mode: &str) {
        let mut entries = lock(&self.entries);
        if let Some(entry) = entries.get_mut(terminal_id) {
            let before = entry.agent.clone();
            entry.agent.status.permission_mode = Some(mode.to_string());
            self.publish(entry, terminal_id, &before);
        }
    }

    /// Atomically claims a fallback-captured conversation id if no other live entry of the same
    /// engine already holds it and this terminal has none yet. Returns `true` if claimed.
    pub(crate) fn claim_captured_session_id(
        self: &Arc<Self>,
        terminal_id: &str,
        session_id: String,
    ) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let mut entries = lock(&self.entries);
        let Some(engine_id) = entries.get(terminal_id).map(|e| e.agent.engine_id.clone()) else {
            return false;
        };
        let taken = entries.iter().any(|(tid, e)| {
            tid != terminal_id
                && e.agent.engine_id == engine_id
                && e.agent.provider_session_id.as_deref() == Some(session_id.as_str())
        });
        if taken {
            return false;
        }
        let Some(entry) = entries.get_mut(terminal_id) else {
            return false;
        };
        if entry.agent.provider_session_id.is_some() {
            return false;
        }
        let before = entry.agent.clone();
        entry.agent.provider_session_id = Some(session_id);
        entry.session_id_captured = true;
        self.publish(entry, terminal_id, &before);
        true
    }

    pub(crate) fn known_provider_session_ids(&self, engine_id: &str) -> Vec<String> {
        lock(&self.entries)
            .values()
            .filter(|e| e.agent.engine_id == engine_id)
            .filter_map(|e| e.agent.provider_session_id.clone())
            .collect()
    }

    /// Marks a prompt as on its way for at most `within`; any hook signal but `SessionStart` settles it.
    pub(crate) fn owe_prompt(&self, terminal_id: &str, within: Duration) {
        if let Some(entry) = lock(&self.entries).get_mut(terminal_id) {
            entry.prompt_owed_until = Some(Instant::now() + within);
        }
    }

    /// `Some(true)` when no task delivers the held messages yet, so the caller starts one.
    pub(crate) fn hold(&self, terminal_id: &str, text: String) -> Option<bool> {
        let mut entries = lock(&self.entries);
        let entry = entries.get_mut(terminal_id)?;
        entry.held.push_back(text);
        Some(!std::mem::replace(&mut entry.draining, true))
    }

    pub(crate) fn holds(&self, terminal_id: &str) -> bool {
        lock(&self.entries)
            .get(terminal_id)
            .is_some_and(|entry| !entry.held.is_empty())
    }

    /// `None` ends the delivering task.
    pub(crate) fn next_held(&self, terminal_id: &str) -> Option<String> {
        let mut entries = lock(&self.entries);
        let entry = entries.get_mut(terminal_id)?;
        let next = entry.held.pop_front();
        entry.draining = next.is_some();
        next
    }

    pub(crate) fn clear_prompt_owed(&self, terminal_id: &str) {
        if let Some(entry) = lock(&self.entries).get_mut(terminal_id) {
            entry.prompt_owed_until = None;
        }
    }

    /// A spawner answered the lone prompt it read as ask `ask`, so a wait right after doesn't still
    /// see it asking. An ask opened since is left alone, and a prompt shown before the session
    /// starts goes back to `Starting`, for `SessionStart` to idle it.
    pub(crate) fn answered(self: &Arc<Self>, terminal_id: &str, ask: u64) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return;
        };
        if entry.ask != ask || !asking(entry.agent.state) || entry.asks.len() > 1 {
            return;
        }
        let before = entry.agent.clone();
        close_ask(entry);
        self.publish(entry, terminal_id, &before);
    }

    /// The ask a codex app-server's approval request arrived in.
    #[cfg(unix)]
    pub(crate) fn ask_of(&self, terminal_id: &str) -> Option<u64> {
        lock(&self.entries).get(terminal_id).map(|e| e.ask)
    }

    /// A codex app-server's approval, requested in ask `ask`, was answered. Of several open asks
    /// the oldest goes, as codex shows its approvals one at a time; a later ask is left alone.
    #[cfg(unix)]
    pub(crate) fn approval_resolved(self: &Arc<Self>, terminal_id: &str, ask: u64) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return;
        };
        if entry.ask != ask || entry.agent.state != PtyAgentState::AwaitingPermission {
            return;
        }
        let before = entry.agent.clone();
        if entry.asks.len() > 1 {
            entry.asks.remove(0);
        } else {
            close_ask(entry);
        }
        self.publish(entry, terminal_id, &before);
    }

    /// A resumed embedded codex fires no hook before a prompt, so its composer on screen is the
    /// TUI up: `Starting` goes `Idle`.
    pub(crate) fn watch_resumed_codex(self: &Arc<Self>, terminal_id: &str) {
        let Some(screen) = lock(&self.entries)
            .get(terminal_id)
            .and_then(|e| e.codex_screen.clone())
        else {
            return;
        };
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::spawn(async move {
            let deadline = Instant::now() + COMPOSER_WAIT;
            while !screen.rows().is_some_and(|rows| codex_ready(&rows)) {
                if Instant::now() >= deadline || !lock(&agents.entries).contains_key(&id) {
                    return;
                }
                tokio::time::sleep(COMPOSER_POLL).await;
            }
            agents.tui_up(&id);
        });
    }

    fn tui_up(self: &Arc<Self>, terminal_id: &str) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries
            .get_mut(terminal_id)
            .filter(|e| e.agent.state == PtyAgentState::Starting)
        else {
            return;
        };
        let before = entry.agent.clone();
        entry.agent.state = PtyAgentState::Idle;
        self.publish(entry, terminal_id, &before);
    }

    pub(crate) fn startup_prompt(self: &Arc<Self>, terminal_id: &str, showing: bool) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return;
        };
        let before = entry.agent.clone();
        if showing && entry.agent.state == PtyAgentState::Starting {
            entry.startup_prompt = true;
            entry.agent.state = PtyAgentState::AwaitingPermission;
        } else if !showing && std::mem::take(&mut entry.startup_prompt) {
            unprompt(&mut entry.agent);
        }
        self.publish(entry, terminal_id, &before);
    }

    pub(crate) fn apply(self: &Arc<Self>, terminal_id: &str, signal: &AgentSignal) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            tracing::debug!("a {} hook signal for a gone terminal", signal.event);
            return;
        };
        entry.signals += 1;
        // `SessionStart` comes before a spawn's first prompt is even pasted.
        if signal.event != "SessionStart" {
            entry.prompt_owed_until = None;
        }
        // `auto` is claude's own switch on entering or leaving plan mode, not the picker's.
        if entry.switch_pending
            && signal.event == "PostModelSwitch"
            && signal.source.as_deref() != Some("auto")
        {
            entry.switched_to = signal.to_model.clone();
        }
        let before = entry.agent.clone();
        let tasks_before = entry.pending_tasks.clone();
        if std::mem::take(&mut entry.startup_prompt) {
            unprompt(&mut entry.agent);
        }
        let remote = entry.remote.clone();
        fold(
            &mut entry.agent,
            &mut entry.asks,
            &mut entry.session_id_captured,
            &mut entry.pending_tasks,
            &entry.dead_task_ids,
            &mut entry.finished_task_ids,
            signal,
        );
        // A new conversation is titled from its own first prompt.
        if before.title.is_some() && entry.agent.title.is_none() {
            entry.title_tries = 0;
        }
        let own = speaks_for(signal, &entry.agent);
        entry.reply = match own {
            true => whole_reply(entry.reply.take(), &entry.agent, signal),
            false => entry.reply.take(),
        };
        if fold_turn(&mut entry.agent, before.state, signal, now_ms()) {
            entry.turn += 1;
            // Once the resumed agent runs a new turn, a re-run task matching a pre-restart screen
            // label is a fresh run; transcript task ids stay retired because they are unique.
            entry.dead_task_ids.retain(|id| !id.starts_with("screen:"));
        }
        let hook_mode = remote.as_ref().is_none_or(|r| !r.mode_reported());
        fold_status(&mut entry.agent, signal, hook_mode);
        let transcript = signal.transcript_path.as_ref().filter(|_| own);
        let session = signal_session(signal).or(entry.agent.provider_session_id.as_deref());
        let session = session.map(str::to_string);
        let rollout = transcript
            .filter(|_| entry.agent.engine_id == CODEX_ENGINE && remote.is_none())
            .map(|path| (entry.rollout.clone(), PathBuf::from(path), session.clone()));
        let claude_tasks = transcript
            .filter(|_| {
                entry.agent.engine_id == CLAUDE_ENGINE
                    && matches!(
                        signal.event.as_str(),
                        "UserPromptSubmit" | "PostToolUse" | "Stop" | "StopFailure" | "Interrupt"
                    )
            })
            .map(|path| (entry.claude_tasks.clone(), PathBuf::from(path), session));
        let tasks_changed = entry.pending_tasks != tasks_before;
        if entry.agent != before {
            self.publish(entry, terminal_id, &before);
        } else if tasks_changed {
            self.save(entry);
        }
        drop(entries);
        if let Some((tail, path, session)) = rollout {
            self.read_rollout(terminal_id, tail, path, session);
        }
        if let Some((tail, path, session)) = claude_tasks {
            let turn_end = matches!(signal.event.as_str(), "Stop" | "StopFailure" | "Interrupt");
            self.read_claude_tasks(terminal_id, tail, path, session, turn_end);
        }
        let started = signal
            .session_id
            .as_deref()
            .filter(|_| signal.event == "SessionStart");
        if let (Some(remote), Some(thread)) = (remote, started) {
            remote.adopt_thread(thread);
        }
    }

    /// A PTY codex's app-server started a thread of its own in place of the last, as `/clear` and
    /// `/new` do. codex (0.174) fires `SessionStart` only with that thread's first prompt, so the
    /// new session starts here, as that hook would start it.
    #[cfg(unix)]
    pub(crate) fn thread_started(self: &Arc<Self>, terminal_id: &str, thread: &str) {
        let started = AgentSignal {
            event: "SessionStart".into(),
            session_id: Some(thread.to_string()),
            ..Default::default()
        };
        self.apply(terminal_id, &started);
    }

    /// Whether this terminal still wants a title: a hooked agent with none, none in progress, and
    /// tries left. `release_title` ends a claim that stored none.
    pub(crate) fn claim_title(&self, terminal_id: &str) -> bool {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return false;
        };
        if !entry.agent.hooked
            || entry.agent.title.is_some()
            || entry.title_busy
            || entry.title_tries >= TITLE_TRIES
        {
            return false;
        }
        entry.title_busy = true;
        true
    }

    /// Spends one of the terminal's title model calls; false once they are gone.
    pub(crate) fn take_title_try(&self, terminal_id: &str) -> bool {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return false;
        };
        if entry.title_tries >= TITLE_TRIES {
            return false;
        }
        entry.title_tries += 1;
        true
    }

    pub(crate) fn release_title(&self, terminal_id: &str) {
        if let Some(entry) = lock(&self.entries).get_mut(terminal_id) {
            entry.title_busy = false;
        }
    }

    pub(crate) fn set_title(self: &Arc<Self>, terminal_id: &str, title: String) {
        let mut entries = lock(&self.entries);
        if let Some(entry) = entries.get_mut(terminal_id) {
            let before = entry.agent.clone();
            entry.agent.title = Some(title);
            entry.title_busy = false;
            self.publish(entry, terminal_id, &before);
        }
    }

    /// A statusLine run: model, effort, context, plus Antigravity's conversation id and cycle mode.
    pub(crate) fn report_status(self: &Arc<Self>, terminal_id: &str, report: AgentStatusReport) {
        let mode = self.footer(terminal_id);
        let reader = {
            let mut entries = lock(&self.entries);
            let Some(entry) = entries.get_mut(terminal_id) else {
                tracing::debug!("a status report for a gone terminal");
                return;
            };
            if stale_report(entry, report.session_id.as_deref()) {
                tracing::debug!("a status report from another session of {terminal_id}");
                return;
            }
            let before = entry.agent.clone();
            let is_agy = entry.agent.engine_id == ANTIGRAVITY_ENGINE;
            if let Some(session_id) = report.session_id.filter(|id| !id.is_empty()) {
                entry.agent.provider_session_id = Some(session_id);
                entry.session_id_captured = false;
            }
            let keep_persisted = is_agy || entry.agent.state == PtyAgentState::Starting;
            let status = &mut entry.agent.status;
            if !keep_persisted || report.model.is_some() {
                status.model = report.model;
            }
            if !keep_persisted || report.effort.is_some() {
                status.effort = report.effort;
            }
            if report.context.is_some() {
                status.context = report.context;
            }
            if let Some(mode) = mode {
                status.permission_mode = Some(mode.to_string());
            } else if let Some(reported_mode) = report.permission_mode {
                // `agy --dangerously-skip-permissions` still reports `cycle_mode: "auto"`.
                let keep_bypass =
                    is_agy && status.permission_mode.as_deref() == Some("bypassPermissions");
                if !keep_bypass {
                    status.permission_mode = Some(reported_mode);
                }
            }
            self.publish(entry, terminal_id, &before);
            let live = entry.footer_watch.is_some();
            entry.footer_watch = Some(Instant::now() + FOOTER_FOLLOW);
            if live || entry.screen.is_none() {
                return;
            }
            entry.session.subscribe()
        };
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::spawn(async move { agents.follow_footer(reader, &id).await });
    }

    /// Rereads the footer on each output until the watch lapses.
    async fn follow_footer(self: Arc<Self>, mut reader: RingReader, terminal_id: &str) {
        loop {
            let left = match lock(&self.entries)
                .get(terminal_id)
                .and_then(|e| e.footer_watch)
            {
                Some(until) => until.saturating_duration_since(Instant::now()),
                None => return,
            };
            let output = tokio::time::timeout(left, reader.skip()).await;
            if matches!(output, Ok(true)) {
                tokio::time::sleep(FOOTER_COALESCE).await;
                if let Some(mode) = self.footer(terminal_id) {
                    self.set_permission_mode(terminal_id, mode);
                }
            }
            let mut entries = lock(&self.entries);
            let Some(entry) = entries.get_mut(terminal_id) else {
                return;
            };
            let lapsed = entry
                .footer_watch
                .is_none_or(|until| Instant::now() >= until);
            if matches!(output, Ok(false)) || lapsed {
                entry.footer_watch = None;
                return;
            }
        }
    }

    /// The footer is the only sign of a typed shift+tab; `None` while a picker hides it. Read off the lock.
    fn footer(&self, terminal_id: &str) -> Option<&'static str> {
        let screen = lock(&self.entries).get(terminal_id)?.screen.clone()?;
        screen.rows().as_deref().and_then(footer_mode)
    }

    /// Off the async runtime: a first read walks the whole rollout. What it reads belongs to
    /// `session`, and lands only while the agent is in it.
    fn read_rollout(
        self: &Arc<Self>,
        terminal_id: &str,
        tail: Arc<Mutex<RolloutTail>>,
        path: PathBuf,
        session: Option<String>,
    ) {
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::task::spawn_blocking(move || {
            let mut tail = lock(&tail);
            let delta = match tail.read(&path) {
                Ok(delta) => delta,
                Err(e) => {
                    tracing::debug!("codex rollout {} unread: {e}", path.display());
                    return;
                }
            };
            let mut entries = lock(&agents.entries);
            let entry = entries
                .get_mut(&id)
                .filter(|entry| entry.agent.provider_session_id == session);
            if let Some(entry) = entry {
                let before = entry.agent.clone();
                delta.apply(&mut entry.agent.status);
                agents.publish(entry, &id, &before);
            }
        });
    }

    /// Off the async runtime: reads newly appended Claude transcript lines for background tasks
    /// and the task list. What it reads belongs to `session`, and lands only while the agent is in it.
    fn read_claude_tasks(
        self: &Arc<Self>,
        terminal_id: &str,
        tail: Arc<Mutex<ClaudeTaskTail>>,
        path: PathBuf,
        session: Option<String>,
        turn_end: bool,
    ) {
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::task::spawn_blocking(move || {
            let mut tail = lock(&tail);
            let read = match turn_end {
                true => tail.read_turn_end(&path),
                false => tail.read(&path),
            };
            let delta = match read {
                Ok(delta) => delta,
                Err(e) => {
                    tracing::debug!("claude transcript {} unread: {e}", path.display());
                    return;
                }
            };
            let mut entries = lock(&agents.entries);
            let entry = entries
                .get_mut(&id)
                .filter(|entry| entry.agent.provider_session_id == session);
            if let Some(entry) = entry {
                let before = entry.pending_tasks.clone();
                let agent_before = entry.agent.clone();
                entry.agent.tasks.clone_from(&delta.list);
                delta.apply(
                    &mut entry.pending_tasks,
                    &entry.dead_task_ids,
                    &mut entry.finished_task_ids,
                );
                if entry.agent != agent_before {
                    agents.publish(entry, &id, &agent_before);
                } else if entry.pending_tasks != before {
                    agents.save(entry);
                }
            }
        });
    }

    /// Emits a change at once, except one only in activity or status, which goes out at most every 500 ms.
    fn publish(self: &Arc<Self>, entry: &mut Entry, terminal_id: &str, before: &PtyAgent) {
        if entry.agent == *before {
            return;
        }
        if asking(entry.agent.state) && !asking(before.state) {
            entry.ask += 1;
            self.notify_asking(&entry.agent);
        }
        let quiet_only = PtyAgent {
            activity: before.activity.clone(),
            status: before.status.clone(),
            ..entry.agent.clone()
        } == *before;
        let throttled = entry
            .emitted_at
            .map(|at| at.elapsed())
            .filter(|since| *since < ACTIVITY_THROTTLE);
        match throttled {
            Some(since) if quiet_only => {
                if !entry.trailing {
                    entry.trailing = true;
                    let agents = self.clone();
                    let id = terminal_id.to_string();
                    tokio::spawn(async move {
                        tokio::time::sleep(ACTIVITY_THROTTLE - since).await;
                        let mut entries = lock(&agents.entries);
                        if let Some(entry) = entries.get_mut(&id).filter(|e| e.trailing) {
                            agents.emit(entry);
                        }
                    });
                }
            }
            _ => self.emit(entry),
        }
    }

    /// Arms the post-deny settle: claude fires no `Stop` after a deny or Esc.
    pub(crate) fn note_input(self: &Arc<Self>, terminal_id: &str) {
        let reader = {
            let mut entries = lock(&self.entries);
            let Some(entry) = entries.get_mut(terminal_id) else {
                return;
            };
            // Antigravity's screen watcher sees a cancelled turn itself, and quiet there isn't idle.
            if !entry.agent.hooked
                || entry.agent.engine_id == ANTIGRAVITY_ENGINE
                || !settles(entry.agent.state, read_screen(entry).is_some())
            {
                return;
            }
            let live = entry.settle.is_some();
            entry.settle = Some(SettleArm {
                signals: entry.signals,
                at: Instant::now(),
            });
            if live {
                return;
            }
            entry.session.subscribe()
        };
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::spawn(async move { agents.settle(reader, &id).await });
    }

    /// 2 s of no output and no signal since the last input → idle, once the screen shows claude's
    /// input box or an embedded codex's composer; output under it with an ask open is the allowed
    /// call running, since no hook reports an answered permission. Gives up after 30 s of output.
    async fn settle(&self, mut reader: RingReader, terminal_id: &str) {
        loop {
            let quiet = tokio::time::timeout(SETTLE_QUIET, reader.skip()).await;
            let mut entries = lock(&self.entries);
            let Some(entry) = entries.get_mut(terminal_id) else {
                return;
            };
            let Some(arm) = entry.settle else {
                return;
            };
            let stale = entry.signals != arm.signals
                || !settles(entry.agent.state, read_screen(entry).is_some());
            // A person moving a prompt's highlight is input too; the prompt is still open.
            let boxed = read_screen(entry)
                .is_none_or(|(screen, ready)| screen.rows().is_some_and(|rows| ready(&rows)));
            match quiet {
                Ok(true) if !stale && arm.at.elapsed() < SETTLE_GIVE_UP => {
                    if boxed && asking(entry.agent.state) {
                        close_ask(entry);
                        self.emit(entry);
                    }
                    continue;
                }
                Err(_) if !stale && boxed => {
                    entry.agent.state = PtyAgentState::Idle;
                    entry.asks.clear();
                    self.emit(entry);
                }
                _ => {}
            }
            entry.settle = None;
            return;
        }
    }

    /// An agent-spawned PTY may sit in a tab no desktop has shown, so no runtime there notifies (F20's remedy).
    fn notify_asking(&self, agent: &PtyAgent) {
        if agent.spawned_by.is_none() {
            return;
        }
        let body = match agent.state {
            PtyAgentState::AwaitingQuestion => "It is asking a question.",
            _ => "It is waiting on a permission prompt.",
        };
        let _ = self.events.send(RuntimeEvent::UiRequested {
            request: UiRequest::Notify {
                workstream_id: agent.workstream_id.clone(),
                title: format!("{} agent needs you", agent.engine_id),
                body: body.into(),
                session_id: None,
                terminal_id: Some(agent.terminal_id.clone()),
                from_lead: false,
            },
        });
    }

    fn emit(&self, entry: &mut Entry) {
        if !mid_turn(entry.agent.state) {
            entry.agent.turn_started_at = None;
        }
        entry.emitted_at = Some(Instant::now());
        entry.trailing = false;
        if !entry.agent.hooked {
            return;
        }
        self.save(entry);
        let a = &entry.agent;
        let _ = self.events.send(RuntimeEvent::PtyAgentChanged {
            terminal_id: a.terminal_id.clone(),
            workstream_id: a.workstream_id.clone(),
            engine_id: a.engine_id.clone(),
            state: a.state,
            provider_session_id: a.provider_session_id.clone(),
            activity: a.activity.clone(),
            last_reply: a.last_reply.clone(),
            title: a.title.clone(),
            status: a.status.clone(),
        });
    }
}

impl PtyAgents {
    fn save(&self, entry: &mut Entry) {
        self.save_entry(entry, false);
    }

    fn save_entry(&self, entry: &mut Entry, force: bool) {
        let Some(saved) = entry.saved.as_ref() else {
            return;
        };
        if mid_turn(entry.agent.state) {
            entry.nudge_owed = false;
        }
        let Some(next) = next_saved(saved, &entry.agent, &entry.pending_tasks, entry.nudge_owed)
        else {
            return;
        };
        if !force
            && context_only_change(saved, &next)
            && entry
                .context_saved_at
                .is_some_and(|at| at.elapsed() < CONTEXT_SAVE_THROTTLE)
        {
            return;
        }
        let sync = next.clone();
        entry.context_saved_at = Some(Instant::now());
        entry.saved = Some(PtyAgentSync {
            turn_done: false,
            ..next
        });
        self.store.send(StoreOp::Sync(
            entry.agent.terminal_id.clone(),
            Box::new(sync),
        ));
    }
}

fn context_only_change(saved: &PtyAgentSync, next: &PtyAgentSync) -> bool {
    let without_context = |status: &Option<PtyAgentStatus>| {
        status.as_ref().map(|s| PtyAgentStatus {
            context: None,
            ..s.clone()
        })
    };
    next.provider_session_id == saved.provider_session_id
        && next.title == saved.title
        && next.working == saved.working
        && next.turn_done == saved.turn_done
        && next.last_reply == saved.last_reply
        && next.last_reply_stale == saved.last_reply_stale
        && next.pending_tasks == saved.pending_tasks
        && next.tasks == saved.tasks
        && without_context(&next.status) == without_context(&saved.status)
}

fn persisted_status(status: &PtyAgentStatus) -> PtyAgentStatus {
    PtyAgentStatus {
        controllable: false,
        ..status.clone()
    }
}

fn mid_turn(state: PtyAgentState) -> bool {
    matches!(
        state,
        PtyAgentState::Working
            | PtyAgentState::AwaitingPermission
            | PtyAgentState::AwaitingQuestion
    )
}

/// The task list a codex plan leaves, read through the events a native chat folds for it: `None`
/// when those events leave the list alone, as they do for an empty plan.
fn plan_progress(plan: &[PlanStep]) -> Option<Option<TaskProgress>> {
    let events = plan_events(&serde_json::json!({ "plan": plan }));
    let mut list = EventFold::default();
    events.iter().for_each(|event| {
        list.apply(event);
    });
    (!events.is_empty()).then(|| list.tasks().progress())
}

/// The session a signal names, if it names one.
fn signal_session(signal: &AgentSignal) -> Option<&str> {
    signal.session_id.as_deref().filter(|id| !id.is_empty())
}

/// Whether a folded signal belongs to the session the agent is in. A hook from before `/clear`
/// can land after the new `SessionStart`; it names the session it came from.
fn speaks_for(signal: &AgentSignal, agent: &PtyAgent) -> bool {
    signal_session(signal).is_none_or(|id| agent.provider_session_id.as_deref() == Some(id))
}

/// A hook from a session the agent has left still says what the process is doing, but its
/// reply, plan, background tasks and transcript are that session's.
fn without_session_data(signal: &AgentSignal) -> AgentSignal {
    AgentSignal {
        last_assistant_message: None,
        plan: None,
        task_started: None,
        task_stopped: None,
        pending_tasks: None,
        transcript_path: None,
        ..signal.clone()
    }
}

/// Starts the turn clock on a prompt or on entering a turn from rest, keeps it through asks, and
/// stops it at rest. True when the signal started a turn.
fn fold_turn(agent: &mut PtyAgent, before: PtyAgentState, signal: &AgentSignal, now: f64) -> bool {
    let started =
        signal.event == "UserPromptSubmit" || (!mid_turn(before) && mid_turn(agent.state));
    agent.turn_started_at = mid_turn(agent.state).then(|| match started {
        true => now,
        false => agent.turn_started_at.unwrap_or(now),
    });
    started
}

/// Whether a claude statusLine report belongs to a session other than the one its hooks put the
/// agent in. Its runs race the hooks across `/clear`, so one may land on either side of
/// `SessionStart`. A fallback-captured id is still open to the report.
fn stale_report(entry: &Entry, session_id: Option<&str>) -> bool {
    let current = entry.agent.provider_session_id.as_deref();
    entry.agent.engine_id == CLAUDE_ENGINE
        && !entry.session_id_captured
        && session_id
            .filter(|id| !id.is_empty())
            .zip(current)
            .is_some_and(|(reported, current)| reported != current)
}

/// The row a change leaves, or `None` when it leaves it as it was. A launch or a server's kill
/// says nothing about the turn, and an owed nudge keeps a resumed agent working until it lands.
fn next_saved(
    saved: &PtyAgentSync,
    agent: &PtyAgent,
    pending_tasks: &[AgentTask],
    nudge_owed: bool,
) -> Option<PtyAgentSync> {
    let (working, tasks) = match agent.state {
        PtyAgentState::Starting | PtyAgentState::Exited => {
            (saved.working, saved.pending_tasks.clone())
        }
        PtyAgentState::Idle if nudge_owed => (saved.working, saved.pending_tasks.clone()),
        PtyAgentState::Idle => (false, pending_tasks.to_vec()),
        _ => (true, pending_tasks.to_vec()),
    };
    let active_before = saved.active();
    let active_after = working || !tasks.is_empty();
    let status = Some(persisted_status(&agent.status));
    let last_reply = agent.last_reply.clone();
    // A restarted server's agent holds no session or title until its row's.
    let new_session = agent.provider_session_id.is_some()
        && agent.provider_session_id != saved.provider_session_id;
    let last_reply_stale = match agent.state {
        PtyAgentState::Starting | PtyAgentState::Exited => saved.last_reply_stale,
        _ => agent.last_reply_stale && last_reply.is_some(),
    };
    let next = PtyAgentSync {
        provider_session_id: agent
            .provider_session_id
            .clone()
            .or_else(|| saved.provider_session_id.clone()),
        title: agent
            .title
            .clone()
            .or_else(|| saved.title.clone().filter(|_| !new_session)),
        untitled: new_session && agent.title.is_none(),
        working,
        turn_done: active_before && !active_after,
        last_reply,
        last_reply_stale,
        status,
        pending_tasks: tasks,
        tasks: agent.tasks.clone(),
    };
    let unchanged = next.provider_session_id == saved.provider_session_id
        && next.title == saved.title
        && next.working == saved.working
        && next.last_reply == saved.last_reply
        && next.last_reply_stale == saved.last_reply_stale
        && next.status == saved.status
        && next.pending_tasks == saved.pending_tasks
        && next.tasks == saved.tasks;
    (!unchanged).then_some(next)
}

enum StoreOp {
    Upsert(Box<PtyAgentRow>),
    Sync(String, Box<PtyAgentSync>),
    Delete(String),
    Flush(mpsc::SyncSender<()>),
}

/// One writer thread, so the rows change in the order the agents did, off the entries lock.
struct PtyStore {
    tx: mpsc::Sender<StoreOp>,
}

impl PtyStore {
    /// Holds the database weakly: a strong handle here outlives the runtime at exit, so SQLite
    /// never closes it and never checkpoints the WAL into the main file.
    fn spawn(db: Arc<Db>) -> Self {
        let db = Arc::downgrade(&db);
        let (tx, rx) = mpsc::channel::<StoreOp>();
        let spawned = std::thread::Builder::new()
            .name("pty-agent-store".into())
            .spawn(move || {
                for op in rx {
                    let (id, written) = match (op, db.upgrade()) {
                        (StoreOp::Flush(done), _) => {
                            let _ = done.send(());
                            continue;
                        }
                        (_, None) => break,
                        (StoreOp::Upsert(row), Some(db)) => {
                            (row.terminal_id.clone(), db.upsert_pty_agent(&row))
                        }
                        (StoreOp::Sync(id, sync), Some(db)) => {
                            let written = db.sync_pty_agent(&id, &sync);
                            (id, written)
                        }
                        (StoreOp::Delete(id), Some(db)) => {
                            let written = db.delete_pty_agent(&id);
                            (id, written)
                        }
                    };
                    if let Err(e) = written {
                        tracing::warn!("terminal {id}: its resume record was not written: {e}");
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("PTY agents will not resume after a restart: no store thread: {e}");
        }
        Self { tx }
    }

    fn send(&self, op: StoreOp) {
        let _ = self.tx.send(op);
    }

    fn flush(&self) {
        let (done, flushed) = mpsc::sync_channel(1);
        self.send(StoreOp::Flush(done));
        if flushed.recv_timeout(FLUSH_WAIT).is_err() {
            tracing::warn!("PTY agent records may be behind: their writer did not answer");
        }
    }
}

/// The reply `fold` just cut for `agent.last_reply`, whole; `None` once that clears.
fn whole_reply(kept: Option<String>, agent: &PtyAgent, signal: &AgentSignal) -> Option<String> {
    match (&agent.last_reply, &signal.last_assistant_message) {
        (None, _) => None,
        (Some(_), Some(reply)) if signal.event == "Stop" => Some(reply.clone()),
        (Some(_), _) => kept,
    }
}

pub(super) fn asking(state: PtyAgentState) -> bool {
    matches!(
        state,
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion
    )
}

/// The ask on screen was answered: a startup prompt goes back to `Starting`, for `SessionStart`
/// to idle it, and any other leaves the turn running.
fn close_ask(entry: &mut Entry) {
    if std::mem::take(&mut entry.startup_prompt) {
        unprompt(&mut entry.agent);
    } else {
        entry.asks.clear();
        entry.agent.state = PtyAgentState::Working;
    }
}

/// A settle may have idled it since.
fn unprompt(agent: &mut PtyAgent) {
    if agent.state == PtyAgentState::AwaitingPermission {
        agent.state = PtyAgentState::Starting;
    }
}

/// Whether a screen shows the agent's input box.
type InputBox = fn(&[String]) -> bool;

/// The screen the settle reads, and how it knows the agent's input box.
fn read_screen(entry: &Entry) -> Option<(&Arc<Screen>, InputBox)> {
    let claude = entry.screen.as_ref().map(|s| (s, ready as InputBox));
    claude.or_else(|| {
        entry
            .codex_screen
            .as_ref()
            .map(|s| (s, codex_ready as InputBox))
    })
}

/// Without a screen to read (a codex over its app-server), a quiet ask can't be told from a denied one.
fn settles(state: PtyAgentState, mirrored: bool) -> bool {
    match state {
        PtyAgentState::Working => true,
        PtyAgentState::AwaitingPermission | PtyAgentState::AwaitingQuestion => mirrored,
        _ => false,
    }
}

fn fold(
    agent: &mut PtyAgent,
    asks: &mut Vec<ToolKey>,
    session_id_captured: &mut bool,
    pending_tasks: &mut Vec<AgentTask>,
    dead_task_ids: &HashSet<String>,
    finished_task_ids: &mut HashSet<String>,
    signal: &AgentSignal,
) {
    let was_asking = asking(agent.state);
    let tool = || {
        signal
            .tool_name
            .clone()
            .map(|name| (name, signal.tool_target.clone()))
    };
    let tool_activity = || {
        signal
            .tool_name
            .as_ref()
            .map(|tool| match &signal.tool_target {
                Some(target) => format!("{tool} {target}"),
                None => tool.clone(),
            })
    };
    if let Some(id) = signal.session_id.as_ref().filter(|id| !id.is_empty()) {
        if signal.event == "SessionStart"
            || agent.provider_session_id.is_none()
            || *session_id_captured
        {
            if signal.event == "SessionStart"
                && !*session_id_captured
                && agent
                    .provider_session_id
                    .as_deref()
                    .is_some_and(|prev| prev != id)
            {
                agent.last_reply = None;
                agent.last_reply_stale = false;
                agent.status.context = None;
                agent.tasks = None;
                agent.title = None;
                pending_tasks.clear();
                finished_task_ids.clear();
            }
            agent.provider_session_id = Some(id.clone());
            *session_id_captured = false;
        }
    } else if signal.event == "SessionStart" && *session_id_captured {
        agent.provider_session_id = None;
        *session_id_captured = false;
    }
    let foreign;
    let signal = match speaks_for(signal, agent) {
        true => signal,
        false => {
            foreign = without_session_data(signal);
            &foreign
        }
    };
    if let Some(tasks) = signal.plan.as_deref().and_then(plan_progress) {
        agent.tasks = tasks;
    }
    match signal.event.as_str() {
        "SessionStart" => {
            // Exited too: `/clear` ends one session and starts the next in the same process.
            if matches!(agent.state, PtyAgentState::Starting | PtyAgentState::Exited) {
                agent.state = PtyAgentState::Idle;
            }
        }
        "UserPromptSubmit" => {
            agent.state = PtyAgentState::Working;
            agent.activity = None;
            agent.last_reply_stale = agent.last_reply.is_some();
        }
        "PreToolUse" if signal.tool_name.as_deref() == Some("AskUserQuestion") => {
            agent.state = PtyAgentState::AwaitingQuestion;
            agent.last_reply_stale = agent.last_reply.is_some();
            asks.extend(tool());
        }
        // A parallel or subagent tool's hooks don't answer the ask on screen; its own result does.
        "PreToolUse" if was_asking => {}
        "PostToolUse" if was_asking => {
            if let Some(at) = tool().and_then(|key| asks.iter().position(|a| *a == key)) {
                asks.remove(at);
                if asks.is_empty() {
                    agent.state = PtyAgentState::Working;
                    agent.activity = tool_activity();
                }
            }
        }
        "PreToolUse" | "PostToolUse" => {
            agent.state = PtyAgentState::Working;
            agent.activity = tool_activity();
            agent.last_reply_stale = agent.last_reply.is_some();
        }
        "PermissionRequest" => {
            agent.state = PtyAgentState::AwaitingPermission;
            agent.last_reply_stale = agent.last_reply.is_some();
            match tool() {
                None => asks.clear(),
                Some(key) => {
                    // A question's own `PreToolUse` already holds its key, and only one `PostToolUse` follows.
                    if key.0 != "AskUserQuestion" {
                        // Another call asking means the question is gone, unless the engine says
                        // when one closes: an opencode form stays open beside a permission ask.
                        if agent.engine_id != OPENCODE_ENGINE {
                            asks.retain(|a| a.0 != "AskUserQuestion");
                        }
                        asks.push(key);
                    } else if !asks.contains(&key) {
                        asks.push(key);
                    }
                }
            }
        }
        "Notification" if was_asking => {}
        "Notification" => match signal.notification_type.as_deref() {
            Some("permission_prompt") => {
                agent.state = PtyAgentState::AwaitingPermission;
                agent.last_reply_stale = agent.last_reply.is_some();
            }
            Some("idle_prompt") => agent.state = PtyAgentState::Idle,
            _ => {}
        },
        "Stop" => {
            agent.state = PtyAgentState::Idle;
            if let Some(reply) = &signal.last_assistant_message {
                agent.last_reply = Some(truncate_last_reply(reply, LAST_REPLY_BYTES));
                agent.last_reply_stale = false;
            }
        }
        "Interrupt" => agent.state = PtyAgentState::Idle,
        "StopFailure" => {
            agent.state = PtyAgentState::Idle;
            agent.activity = signal.reason.clone();
        }
        // The token stays live until the PTY exits: the process can outlive its session.
        "SessionEnd" => {
            agent.state = PtyAgentState::Exited;
            agent.activity = signal.reason.clone();
        }
        _ => {}
    }
    if !asking(agent.state) {
        asks.clear();
    }
    if let Some(id) = &signal.task_stopped {
        finished_task_ids.insert(id.clone());
        pending_tasks.retain(|task| task.id != *id);
    }
    if let Some(task) = &signal.task_started {
        if !dead_task_ids.contains(&task.id)
            && !finished_task_ids.contains(&task.id)
            && !pending_tasks.iter().any(|existing| existing.id == task.id)
        {
            pending_tasks.push(task.clone());
        }
    }
    if let Some(tasks) = &signal.pending_tasks {
        *pending_tasks = tasks
            .iter()
            .filter(|task| {
                !dead_task_ids.contains(&task.id) && !finished_task_ids.contains(&task.id)
            })
            .cloned()
            .collect();
    }
}

/// What the hooks say about the agent's settings; claude's `effort` rides tool and Stop hooks, codex's `model` most.
/// A remote codex's hooks know only default or bypass, so its app-server's mode stands once reported.
fn fold_status(agent: &mut PtyAgent, signal: &AgentSignal, hook_mode: bool) {
    let status = &mut agent.status;
    if let Some(mode) = signal.permission_mode.as_ref().filter(|_| hook_mode) {
        status.permission_mode = Some(mode.clone());
    }
    if let Some(effort) = &signal.effort {
        status.effort = Some(effort.clone());
    }
    let model = match signal.event.as_str() {
        "PostModelSwitch" => &signal.to_model,
        _ => &signal.model,
    };
    if let Some(model) = model {
        status.model = Some(model.clone());
    }
}

/// Ends the app-servers a crashed server left, by their pid files, then drops their sockets.
fn prune_app_servers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    let has = |path: &Path, ext: &str| path.extension().is_some_and(|e| e == ext);
    for pid_file in paths.iter().filter(|p| has(p, "pid")) {
        crate::process::orphan::reap_now(pid_file);
    }
    for socket in paths.iter().filter(|p| has(p, "sock")) {
        if let Err(e) = std::fs::remove_file(socket) {
            tracing::warn!("could not prune {}: {e}", socket.display());
        }
    }
}

/// Only xterm's own answers to the TUI's queries: they are not a human at the keyboard.
pub(crate) fn is_terminal_reply(bytes: &[u8]) -> bool {
    let mut rest = bytes;
    while !rest.is_empty() {
        match reply_len(rest) {
            Some(n) => rest = &rest[n..],
            None => return false,
        }
    }
    !bytes.is_empty()
}

fn reply_len(b: &[u8]) -> Option<usize> {
    const ESC: u8 = 0x1b;
    match b {
        [ESC, b'[', body @ ..] => {
            let end = body.iter().position(|c| (0x40..=0x7e).contains(c))?;
            let (params, last) = (&body[..end], body[end]);
            let reply = match last {
                // Cursor-position report.
                b'R' => !params.is_empty(),
                b'c' => matches!(params.first(), Some(b'?' | b'>')),
                // Status reports, the colour-scheme one (`? 997 ; N`) included; no key ends in `n`.
                b'n' => true,
                b'I' | b'O' => params.is_empty(),
                // DECRQM, private or ANSI.
                b'y' => params.last() == Some(&b'$'),
                _ => false,
            };
            reply.then_some(end + 3)
        }
        [ESC, b']' | b'P', body @ ..] => {
            let end = body.iter().enumerate().find_map(|(i, c)| match c {
                0x07 => Some(i + 1),
                &ESC if body.get(i + 1) == Some(&b'\\') => Some(i + 2),
                _ => None,
            })?;
            Some(end + 2)
        }
        _ => None,
    }
}

/// Truncates a reply to at most `max_bytes`, cutting at a line boundary (or a word boundary
/// when no newline lies in the trailing half) and appending `\n…(truncated, N bytes total)`.
pub fn truncate_last_reply(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let total = text.len();
    let marker = format!("\n…(truncated, {total} bytes total)");
    let Some(budget) = max_bytes.checked_sub(marker.len()).filter(|&b| b > 0) else {
        let cut = floor_char_boundary(text, max_bytes);
        return text[..cut].to_string();
    };
    let limit = floor_char_boundary(text, budget);
    let prefix = &text[..limit];
    let min_boundary = budget / 2;
    let next_byte = text.as_bytes().get(limit).copied();
    let next_char = text[limit..].chars().next();

    let cut = if next_byte == Some(b'\n') {
        prefix.trim_end_matches('\r')
    } else if let Some(nl) = prefix
        .rfind('\n')
        .filter(|&i| i >= min_boundary && !prefix[..i].trim().is_empty())
    {
        prefix[..nl].trim_end_matches('\r')
    } else if next_char.is_some_and(char::is_whitespace) {
        prefix.trim_end()
    } else if let Some(ws) = prefix
        .rfind(char::is_whitespace)
        .filter(|&i| i >= min_boundary && !prefix[..i].trim().is_empty())
    {
        prefix[..ws].trim_end()
    } else {
        prefix
    };
    format!("{cut}{marker}")
}

/// Whether `truncate_last_reply` cut this text.
pub(crate) fn is_cut_reply(text: &str) -> bool {
    text.rsplit_once("\n…(truncated, ")
        .and_then(|(_, tail)| tail.strip_suffix(" bytes total)"))
        .is_some_and(|total| total.parse::<usize>().is_ok())
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    (0..=max_bytes.min(s.len()))
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(state: PtyAgentState) -> PtyAgent {
        PtyAgent {
            terminal_id: "t1".into(),
            workstream_id: "ws".into(),
            engine_id: CLAUDE_ENGINE.into(),
            state,
            provider_session_id: Some("p1".into()),
            activity: None,
            last_reply: None,
            last_reply_stale: false,
            spawned_by: None,
            hooked: true,
            title: None,
            status: Default::default(),
            turn_started_at: None,
            tasks: None,
        }
    }

    fn saved(working: bool) -> PtyAgentSync {
        PtyAgentSync {
            provider_session_id: Some("p1".into()),
            title: None,
            untitled: false,
            working,
            turn_done: false,
            last_reply: None,
            last_reply_stale: false,
            status: Some(Default::default()),
            pending_tasks: Vec::new(),
            tasks: None,
        }
    }

    #[test]
    fn a_turn_starting_marks_the_row_working() {
        let next = next_saved(&saved(false), &agent(PtyAgentState::Working), &[], false).unwrap();
        assert!(next.working && !next.turn_done);
        let asking = next_saved(
            &saved(false),
            &agent(PtyAgentState::AwaitingQuestion),
            &[],
            false,
        );
        assert!(asking.unwrap().working);
    }

    #[test]
    fn a_turn_ending_clears_working_and_counts_as_done() {
        let next = next_saved(&saved(true), &agent(PtyAgentState::Idle), &[], false).unwrap();
        assert!(!next.working && next.turn_done);
    }

    #[test]
    fn the_servers_kill_and_a_relaunch_leave_the_turn_state() {
        for state in [PtyAgentState::Exited, PtyAgentState::Starting] {
            assert_eq!(next_saved(&saved(true), &agent(state), &[], false), None);
            assert_eq!(next_saved(&saved(false), &agent(state), &[], false), None);
        }
    }

    #[test]
    fn a_resumed_agent_stays_working_until_its_nudge_starts_a_turn() {
        assert_eq!(
            next_saved(&saved(true), &agent(PtyAgentState::Idle), &[], true),
            None
        );
        // An idle agent resumed by hand owes nothing, and an owed nudge never makes one working.
        assert_eq!(
            next_saved(&saved(false), &agent(PtyAgentState::Idle), &[], true),
            None
        );
    }

    #[test]
    fn a_new_title_or_session_id_is_written_without_touching_the_turn() {
        let mut titled = agent(PtyAgentState::Idle);
        titled.title = Some("Fix the build".into());
        titled.provider_session_id = Some("p2".into());
        let next = next_saved(&saved(false), &titled, &[], false).unwrap();
        assert_eq!(next.title.as_deref(), Some("Fix the build"));
        assert_eq!(next.provider_session_id.as_deref(), Some("p2"));
        assert!(!next.working && !next.turn_done);
    }

    fn fold_signal(
        agent: &mut PtyAgent,
        asks: &mut Vec<ToolKey>,
        captured: &mut bool,
        signal: &AgentSignal,
    ) {
        let mut pending = Vec::new();
        let dead = HashSet::new();
        let mut finished = HashSet::new();
        fold(
            agent,
            asks,
            captured,
            &mut pending,
            &dead,
            &mut finished,
            signal,
        );
    }

    /// The signals the hook face makes of an opencode turn (hook.rs `trim_opencode`): its
    /// plugin's ready, a session, a run with a permission ask, a todo list and a question.
    #[test]
    fn an_opencode_turn_folds_its_asks_replies_and_todos() {
        let mut opencode = agent(PtyAgentState::Starting);
        opencode.engine_id = OPENCODE_ENGINE.into();
        let (mut asks, mut captured) = (Vec::new(), false);
        let hook = |event: &str, tool: Option<&str>, target: Option<&str>| AgentSignal {
            event: event.into(),
            session_id: Some("ses_1".into()),
            tool_name: tool.map(str::to_string),
            tool_target: target.map(str::to_string),
            ..Default::default()
        };
        let mut step = |signal: AgentSignal| {
            fold_signal(&mut opencode, &mut asks, &mut captured, &signal);
            (opencode.state, asks.len())
        };
        let ready = AgentSignal {
            event: "SessionStart".into(),
            ..Default::default()
        };
        assert_eq!(step(ready), (PtyAgentState::Idle, 0));
        assert_eq!(
            step(hook("SessionStart", None, None)),
            (PtyAgentState::Idle, 0)
        );
        assert_eq!(
            step(hook("UserPromptSubmit", None, None)),
            (PtyAgentState::Working, 0)
        );
        step(hook("PreToolUse", Some("Bash"), Some("echo hi")));
        assert_eq!(
            step(hook("PermissionRequest", Some("Bash"), Some("echo hi"))),
            (PtyAgentState::AwaitingPermission, 1)
        );
        let todos = AgentSignal {
            plan: Some(vec![
                PlanStep {
                    step: "probe".into(),
                    status: "completed".into(),
                },
                PlanStep {
                    step: "fix".into(),
                    status: "in_progress".into(),
                },
                PlanStep {
                    step: "skip".into(),
                    status: "cancelled".into(),
                },
            ]),
            ..hook("PreToolUse", Some("TodoWrite"), None)
        };
        assert_eq!(
            step(todos),
            (PtyAgentState::AwaitingPermission, 1),
            "a parallel call doesn't answer the ask"
        );
        assert_eq!(
            step(hook("PostToolUse", Some("Bash"), Some("echo hi"))),
            (PtyAgentState::Working, 0),
            "the reply answers it"
        );
        step(hook("PostToolUse", Some("Bash"), None));
        assert_eq!(
            step(hook("PreToolUse", Some("AskUserQuestion"), None)),
            (PtyAgentState::AwaitingQuestion, 1)
        );
        assert_eq!(
            step(hook("PermissionRequest", Some("Bash"), Some("ls"))),
            (PtyAgentState::AwaitingPermission, 2),
            "a parallel call's ask leaves the form open"
        );
        let (state, open) = step(hook("PostToolUse", Some("Bash"), Some("ls")));
        assert!(asking(state) && open == 1, "the form still waits");
        assert_eq!(
            step(hook("PostToolUse", Some("AskUserQuestion"), None)),
            (PtyAgentState::Working, 0)
        );
        let stop = AgentSignal {
            last_assistant_message: Some("done".into()),
            ..hook("Stop", None, None)
        };
        assert_eq!(step(stop), (PtyAgentState::Idle, 0));
        assert_eq!(opencode.provider_session_id.as_deref(), Some("ses_1"));
        assert_eq!(opencode.last_reply.as_deref(), Some("done"));
        let tasks = opencode.tasks.clone().expect("the todo list");
        assert_eq!((tasks.done, tasks.total), (2, 3));
        assert_eq!(tasks.active.as_deref(), Some("fix"));
    }

    #[test]
    fn a_late_hook_from_the_last_session_folds_its_turn_but_none_of_its_data() {
        let mut claude = agent(PtyAgentState::Working);
        let (mut asks, mut captured) = (Vec::new(), false);
        let (mut pending, mut finished) = (Vec::new(), HashSet::new());
        let late = |event: &str| AgentSignal {
            event: event.into(),
            session_id: Some("p0".into()),
            last_assistant_message: Some("the old session's reply".into()),
            task_started: Some(AgentTask {
                id: "b1".into(),
                label: "sleep 60".into(),
            }),
            ..Default::default()
        };
        fold(
            &mut claude,
            &mut asks,
            &mut captured,
            &mut pending,
            &HashSet::new(),
            &mut finished,
            &late("Stop"),
        );
        assert_eq!(claude.provider_session_id.as_deref(), Some("p1"));
        assert_eq!(claude.state, PtyAgentState::Idle, "the turn still folds");
        assert_eq!(claude.last_reply, None, "session p0's reply shows on p1");
        assert!(
            pending.is_empty(),
            "session p0's background task shows on p1"
        );
    }

    #[test]
    fn fold_captures_session_id_on_first_signal_and_updates_on_session_start() {
        let mut agy = agent(PtyAgentState::Idle);
        agy.engine_id = ANTIGRAVITY_ENGINE.into();
        agy.provider_session_id = None;
        let mut asks = Vec::new();
        let mut captured = false;

        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "UserPromptSubmit".into(),
                session_id: Some("conv-1".into()),
                ..Default::default()
            },
        );
        assert_eq!(agy.state, PtyAgentState::Working);
        assert_eq!(agy.provider_session_id.as_deref(), Some("conv-1"));
        assert!(!captured);

        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "SessionStart".into(),
                session_id: Some("conv-2".into()),
                ..Default::default()
            },
        );
        assert_eq!(agy.provider_session_id.as_deref(), Some("conv-2"));
        assert!(!captured);
    }

    #[test]
    fn hook_signal_overrides_a_fallback_captured_session_id() {
        let mut agy = agent(PtyAgentState::Working);
        agy.engine_id = ANTIGRAVITY_ENGINE.into();
        agy.provider_session_id = Some("wrong-fallback".into());
        let mut asks = Vec::new();
        let mut captured = true;

        // PreInvocation (`UserPromptSubmit`) carrying the agent's real conversationId must correct it.
        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "UserPromptSubmit".into(),
                session_id: Some("real-conv".into()),
                ..Default::default()
            },
        );
        assert_eq!(agy.provider_session_id.as_deref(), Some("real-conv"));
        assert!(!captured);

        // Once authoritative, a non-SessionStart signal does not clobber it.
        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "Stop".into(),
                session_id: Some("other".into()),
                ..Default::default()
            },
        );
        assert_eq!(agy.provider_session_id.as_deref(), Some("real-conv"));
    }

    #[test]
    fn toolless_permission_request_clears_stale_question_asks() {
        let mut agy = agent(PtyAgentState::Working);
        agy.engine_id = ANTIGRAVITY_ENGINE.into();
        let mut asks = vec![("AskUserQuestion".into(), None)];
        let mut captured = false;

        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "PermissionRequest".into(),
                tool_name: None,
                ..Default::default()
            },
        );
        assert_eq!(agy.state, PtyAgentState::AwaitingPermission);
        assert!(asks.is_empty(), "stale AskUserQuestion must be cleared");
    }

    #[test]
    fn truncate_last_reply_cuts_cleanly_at_line_or_word_boundary_and_stays_bounded() {
        assert_eq!(truncate_last_reply("short reply", 64), "short reply");

        // Multi-line text cuts at a line boundary and appends the byte-count marker.
        let lines = (0..120)
            .map(|i| format!("line {i:03}: the quick brown fox jumps over the lazy dog"))
            .collect::<Vec<_>>()
            .join("\n");
        let cut = truncate_last_reply(&lines, LAST_REPLY_BYTES);
        assert!(cut.len() <= LAST_REPLY_BYTES, "len={}", cut.len());
        let expected_marker = format!("\n…(truncated, {} bytes total)", lines.len());
        let body = cut
            .strip_suffix(&expected_marker)
            .expect("truncation marker");
        assert!(lines.starts_with(body));
        assert_eq!(
            lines.as_bytes()[body.len()],
            b'\n',
            "must cut at a line boundary"
        );
        // Idempotent when passed through again.
        assert_eq!(truncate_last_reply(&cut, LAST_REPLY_BYTES), cut);

        // Single long line with no newline falls back to a word boundary.
        let prose = "unblock the signal mask with sigprocmask ".repeat(200);
        let cut = truncate_last_reply(&prose, LAST_REPLY_BYTES);
        assert!(cut.len() <= LAST_REPLY_BYTES);
        let expected_marker = format!("\n…(truncated, {} bytes total)", prose.len());
        let body = cut.strip_suffix(&expected_marker).expect("marker");
        assert!(prose.starts_with(body));
        assert!(
            prose[body.len()..].starts_with(char::is_whitespace),
            "must cut at a word boundary, ended at: {:?}",
            &body[body.len().saturating_sub(20)..]
        );

        // Short header followed by one huge paragraph falls back to a word boundary rather than
        // throwing away the entire paragraph.
        let headed = format!("# Summary\n{}", "word ".repeat(1500));
        let cut = truncate_last_reply(&headed, LAST_REPLY_BYTES);
        assert!(cut.len() <= LAST_REPLY_BYTES);
        assert!(
            cut.len() > LAST_REPLY_BYTES / 2,
            "kept paragraph body: {}",
            cut.len()
        );

        // Solid multi-byte UTF-8 blob with no whitespace cuts cleanly on a char boundary.
        let blob = "é".repeat(3000);
        let cut = truncate_last_reply(&blob, LAST_REPLY_BYTES);
        assert!(cut.len() <= LAST_REPLY_BYTES);
        assert!(cut.ends_with(&format!("\n…(truncated, {} bytes total)", blob.len())));
    }

    #[test]
    fn a_cut_last_reply_keeps_the_whole_one_until_the_session_changes() {
        let essay = (0..1500)
            .map(|i| format!("sentence {i:04} of a long essay"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut agy = agent(PtyAgentState::Working);
        let (mut asks, mut captured) = (Vec::new(), false);
        let mut step = |agy: &mut PtyAgent, kept: Option<String>, signal: AgentSignal| {
            fold_signal(agy, &mut asks, &mut captured, &signal);
            whole_reply(kept, agy, &signal)
        };

        let whole = step(
            &mut agy,
            None,
            AgentSignal {
                event: "Stop".into(),
                last_assistant_message: Some(essay.clone()),
                ..Default::default()
            },
        );
        let cut = agy.last_reply.clone().unwrap();
        assert!(cut.len() <= LAST_REPLY_BYTES && is_cut_reply(&cut), "{cut}");
        assert_eq!(whole.as_deref(), Some(essay.as_str()));
        assert!(!is_cut_reply(&essay));

        let whole = step(
            &mut agy,
            whole,
            AgentSignal {
                event: "UserPromptSubmit".into(),
                ..Default::default()
            },
        );
        assert_eq!(whole.as_deref(), Some(essay.as_str()), "kept while stale");
        assert!(agy.last_reply_stale);

        let whole = step(
            &mut agy,
            whole,
            AgentSignal {
                event: "SessionStart".into(),
                session_id: Some("p2".into()),
                ..Default::default()
            },
        );
        assert_eq!((whole, agy.last_reply.as_deref()), (None, None));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_snapshot_carries_the_whole_reply_its_listing_cuts() {
        let root = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime_hooked(root.path()).await;
        let id = super::super::launch_stub_claude(&rt, root.path()).await;
        let essay = "word ".repeat(3 * LAST_REPLY_BYTES);
        for signal in [
            AgentSignal {
                event: "UserPromptSubmit".into(),
                ..Default::default()
            },
            AgentSignal {
                event: "Stop".into(),
                last_assistant_message: Some(essay.clone()),
                ..Default::default()
            },
        ] {
            rt.pty_agents.apply(&id, &signal);
        }
        let now = rt.pty_agents.snapshot(&id).unwrap();
        assert_eq!(now.reply.as_deref(), Some(essay.as_str()));
        let listed = rt.pty_agents.list(None).pop().unwrap();
        assert!(listed.last_reply.is_some_and(|r| is_cut_reply(&r)));
        rt.shutdown().await;
    }

    #[test]
    fn last_reply_stale_marks_earlier_turn_replies_while_a_new_turn_runs() {
        let mut agy = agent(PtyAgentState::Idle);
        let mut asks = Vec::new();
        let mut captured = false;

        // First turn finishes with a reply -> fresh.
        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "Stop".into(),
                last_assistant_message: Some("DONE".into()),
                ..Default::default()
            },
        );
        assert_eq!(agy.last_reply.as_deref(), Some("DONE"));
        assert!(!agy.last_reply_stale);

        // Next turn starts -> old reply stays visible, marked stale.
        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "UserPromptSubmit".into(),
                ..Default::default()
            },
        );
        assert_eq!(agy.last_reply.as_deref(), Some("DONE"));
        assert!(agy.last_reply_stale);

        // Permission prompt during turn 2 keeps it stale.
        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "PermissionRequest".into(),
                tool_name: Some("Bash".into()),
                ..Default::default()
            },
        );
        assert_eq!(agy.last_reply.as_deref(), Some("DONE"));
        assert!(agy.last_reply_stale);

        // Interrupting without a new reply leaves the earlier reply marked stale.
        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "Interrupt".into(),
                ..Default::default()
            },
        );
        assert_eq!(agy.last_reply.as_deref(), Some("DONE"));
        assert!(agy.last_reply_stale);

        // Turn 3 finishes with a new reply -> fresh again.
        fold_signal(
            &mut agy,
            &mut asks,
            &mut captured,
            &AgentSignal {
                event: "Stop".into(),
                last_assistant_message: Some("Turn 3 complete".into()),
                ..Default::default()
            },
        );
        assert_eq!(agy.last_reply.as_deref(), Some("Turn 3 complete"));
        assert!(!agy.last_reply_stale);
    }

    #[test]
    fn pending_tasks_keep_an_idle_agent_resumable_and_dead_ids_never_resurface() {
        let task = AgentTask {
            id: "conv/task-1".into(),
            label: "cargo test".into(),
        };
        // Ending a turn with a pending task keeps the row active (working=false, turn_done=false).
        let after_stop = next_saved(
            &saved(true),
            &agent(PtyAgentState::Idle),
            std::slice::from_ref(&task),
            false,
        )
        .unwrap();
        assert!(!after_stop.working);
        assert!(!after_stop.turn_done);
        assert_eq!(after_stop.pending_tasks, vec![task.clone()]);

        // While a restart nudge is owed, SessionStart's Idle preserves pending_tasks.
        assert_eq!(
            next_saved(&after_stop, &agent(PtyAgentState::Idle), &[], true),
            None
        );

        // Once the nudge lands and the agent finishes with no pending tasks, turn_done resets resumes.
        let working = next_saved(&after_stop, &agent(PtyAgentState::Working), &[], false).unwrap();
        assert!(working.working && working.pending_tasks.is_empty());
        let done = next_saved(&working, &agent(PtyAgentState::Idle), &[], false).unwrap();
        assert!(!done.working && done.turn_done && done.pending_tasks.is_empty());

        // fold filters pre-restart dead task ids out of transcript snapshots.
        let mut agy = agent(PtyAgentState::Working);
        let mut asks = Vec::new();
        let mut captured = false;
        let mut pending = Vec::new();
        let dead = HashSet::from([task.id.clone()]);
        let mut finished = HashSet::new();
        let fresh = AgentTask {
            id: "conv/task-2".into(),
            label: "pnpm lint".into(),
        };
        fold(
            &mut agy,
            &mut asks,
            &mut captured,
            &mut pending,
            &dead,
            &mut finished,
            &AgentSignal {
                event: "Stop".into(),
                pending_tasks: Some(vec![task, fresh.clone()]),
                ..Default::default()
            },
        );
        assert_eq!(pending, vec![fresh]);

        // Completion recorded before a late PostToolUse task_started never re-adds the task.
        let mut claude = agent(PtyAgentState::Working);
        let mut claude_pending = Vec::new();
        let mut claude_finished = HashSet::new();
        fold(
            &mut claude,
            &mut asks,
            &mut captured,
            &mut claude_pending,
            &HashSet::new(),
            &mut claude_finished,
            &AgentSignal {
                event: "PostToolUse".into(),
                task_stopped: Some("fast-task".into()),
                ..Default::default()
            },
        );
        fold(
            &mut claude,
            &mut asks,
            &mut captured,
            &mut claude_pending,
            &HashSet::new(),
            &mut claude_finished,
            &AgentSignal {
                event: "PostToolUse".into(),
                task_started: Some(AgentTask {
                    id: "fast-task".into(),
                    label: "quick cmd".into(),
                }),
                ..Default::default()
            },
        );
        assert!(claude_pending.is_empty(), "{claude_pending:?}");
    }

    #[test]
    fn the_turn_clock_starts_on_a_prompt_holds_through_asks_and_stops_at_rest() {
        let mut agent = agent(PtyAgentState::Idle);
        let (mut asks, mut captured, mut pending, mut finished) =
            (Vec::new(), false, Vec::new(), HashSet::new());
        let mut step = |agent: &mut PtyAgent, event: &str, tool: Option<&str>, now: f64| {
            let signal = AgentSignal {
                event: event.into(),
                tool_name: tool.map(str::to_string),
                ..Default::default()
            };
            let before = agent.state;
            fold(
                agent,
                &mut asks,
                &mut captured,
                &mut pending,
                &HashSet::new(),
                &mut finished,
                &signal,
            );
            fold_turn(agent, before, &signal, now);
            agent.turn_started_at
        };
        assert_eq!(
            step(&mut agent, "UserPromptSubmit", None, 1_000.0),
            Some(1_000.0)
        );
        assert_eq!(
            step(&mut agent, "PreToolUse", Some("Bash"), 2_000.0),
            Some(1_000.0)
        );
        assert_eq!(
            step(&mut agent, "PermissionRequest", Some("Bash"), 3_000.0),
            Some(1_000.0)
        );
        assert_eq!(
            step(&mut agent, "PostToolUse", Some("Bash"), 4_000.0),
            Some(1_000.0)
        );
        // A prompt queued mid-turn starts the next turn's clock.
        assert_eq!(
            step(&mut agent, "UserPromptSubmit", None, 5_000.0),
            Some(5_000.0)
        );
        assert_eq!(step(&mut agent, "Stop", None, 6_000.0), None);
        // A turn entered without a prompt (a screen-watched or resumed agent) starts it too.
        assert_eq!(
            step(&mut agent, "PreToolUse", Some("Read"), 7_000.0),
            Some(7_000.0)
        );
        assert_eq!(step(&mut agent, "Interrupt", None, 8_000.0), None);
        assert_eq!(
            step(&mut agent, "UserPromptSubmit", None, 9_000.0),
            Some(9_000.0)
        );
        assert_eq!(step(&mut agent, "SessionEnd", None, 10_000.0), None);
    }

    #[test]
    fn context_only_change_detects_context_ticks_and_not_other_fields() {
        let mut base = saved(true);
        base.status = Some(PtyAgentStatus {
            model: Some("opus".into()),
            context: Some(hyprlayer_models::PtyAgentContext {
                tokens: 1000,
                window: 200_000,
                percent: Some(1),
            }),
            ..Default::default()
        });
        let mut ctx_only = base.clone();
        ctx_only.status.as_mut().unwrap().context = Some(hyprlayer_models::PtyAgentContext {
            tokens: 2000,
            window: 200_000,
            percent: Some(1),
        });
        assert!(context_only_change(&base, &ctx_only));

        let mut model_changed = ctx_only.clone();
        model_changed.status.as_mut().unwrap().model = Some("sonnet".into());
        assert!(!context_only_change(&base, &model_changed));

        let mut reply_changed = ctx_only;
        reply_changed.last_reply = Some("done".into());
        assert!(!context_only_change(&base, &reply_changed));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn report_status_keeps_persisted_context_after_session_start_and_screen_rerun_counts() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let ws = rt
            .db
            .insert_workstream(crate::store::NewWorkstream {
                project_path: dir.path().display().to_string(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: dir.path().display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: hyprlayer_models::WorktreeMode::Inplace,
            })
            .unwrap();
        let pty = crate::terminal::PtySession::spawn(crate::terminal::SpawnTerminal {
            shell: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: dir.path().to_path_buf(),
            cols: 80,
            rows: 24,
            env: Vec::new(),
            workstream_id: ws.id.clone(),
        })
        .unwrap();
        let initial_ctx = hyprlayer_models::PtyAgentContext {
            tokens: 12_345,
            window: 200_000,
            percent: Some(6),
        };
        let mut initial = agent(PtyAgentState::Starting);
        initial.terminal_id = "t-ctx".into();
        initial.workstream_id = ws.id.clone();
        initial.engine_id = CLAUDE_ENGINE.into();
        initial.status.model = Some("claude-opus".into());
        initial.status.context = Some(initial_ctx.clone());
        let record = PtyAgentRow {
            terminal_id: "t-ctx".into(),
            workstream_id: ws.id,
            engine_id: CLAUDE_ENGINE.into(),
            launch: Default::default(),
            spawned_by: None,
            depth: 0,
            mode: None,
            provider_session_id: Some("p1".into()),
            title: None,
            working: false,
            resumes: 0,
            last_reply: None,
            last_reply_stale: false,
            status: initial.status.clone(),
            pending_tasks: Vec::new(),
            tasks: None,
        };
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: pty,
            token: None,
            remote: None,
            record: Some(record),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::from([
                "screen:cargo test".to_string(),
                "conv/task-1".to_string(),
            ]),
            claude_tasks: None,
        });

        // SessionStart moves Claude from Starting -> Idle; a statusLine report with no context
        // afterward must NOT clear the persisted context.
        rt.pty_agents.apply(
            "t-ctx",
            &AgentSignal {
                event: "SessionStart".into(),
                session_id: Some("p1".into()),
                ..Default::default()
            },
        );
        rt.pty_agents.report_status(
            "t-ctx",
            AgentStatusReport {
                model: Some("claude-opus".into()),
                context: None,
                ..Default::default()
            },
        );
        assert_eq!(
            rt.pty_agents
                .snapshot("t-ctx")
                .unwrap()
                .agent
                .status
                .context,
            Some(initial_ctx)
        );
        // Once a report actually carries context, it updates in memory, and rapid context-only
        // updates are throttled in SQLite until server_stopping flushes them.
        tokio::time::sleep(ACTIVITY_THROTTLE + Duration::from_millis(50)).await;
        let updated_ctx = hyprlayer_models::PtyAgentContext {
            tokens: 20_000,
            window: 200_000,
            percent: Some(10),
        };
        rt.pty_agents.report_status(
            "t-ctx",
            AgentStatusReport {
                model: Some("claude-opus".into()),
                context: Some(updated_ctx.clone()),
                ..Default::default()
            },
        );
        rt.pty_agents.flush_store();
        assert_eq!(
            rt.pty_agents
                .snapshot("t-ctx")
                .unwrap()
                .agent
                .status
                .context,
            Some(updated_ctx.clone())
        );
        assert_eq!(
            rt.db.pty_agent("t-ctx").unwrap().unwrap().status.context,
            Some(updated_ctx.clone())
        );

        // Wait past ACTIVITY_THROTTLE so publish calls emit -> save, verifying CONTEXT_SAVE_THROTTLE.
        tokio::time::sleep(ACTIVITY_THROTTLE + Duration::from_millis(50)).await;
        let rapid_ctx = hyprlayer_models::PtyAgentContext {
            tokens: 21_500,
            window: 200_000,
            percent: Some(11),
        };
        rt.pty_agents.report_status(
            "t-ctx",
            AgentStatusReport {
                model: Some("claude-opus".into()),
                context: Some(rapid_ctx.clone()),
                ..Default::default()
            },
        );
        rt.pty_agents.flush_store();
        assert_eq!(
            rt.pty_agents
                .snapshot("t-ctx")
                .unwrap()
                .agent
                .status
                .context,
            Some(rapid_ctx.clone())
        );
        assert_eq!(
            rt.db.pty_agent("t-ctx").unwrap().unwrap().status.context,
            Some(updated_ctx)
        );

        // Before running a new turn, a pre-restart screen id is still filtered out.
        let screen_task = AgentTask {
            id: "screen:cargo test".into(),
            label: "cargo test".into(),
        };
        let old_transcript_task = AgentTask {
            id: "conv/task-1".into(),
            label: "old".into(),
        };
        rt.pty_agents.apply(
            "t-ctx",
            &AgentSignal {
                event: "Stop".into(),
                pending_tasks: Some(vec![screen_task.clone(), old_transcript_task.clone()]),
                ..Default::default()
            },
        );
        rt.pty_agents.flush_store();
        assert!(rt
            .db
            .pty_agent("t-ctx")
            .unwrap()
            .unwrap()
            .pending_tasks
            .is_empty());

        // Once the agent runs a new turn, re-running the same screen task counts as new, while the
        // pre-restart transcript task id stays retired.
        rt.pty_agents.apply(
            "t-ctx",
            &AgentSignal {
                event: "UserPromptSubmit".into(),
                ..Default::default()
            },
        );
        rt.pty_agents.apply(
            "t-ctx",
            &AgentSignal {
                event: "Stop".into(),
                pending_tasks: Some(vec![screen_task.clone(), old_transcript_task]),
                ..Default::default()
            },
        );
        rt.pty_agents.flush_store();
        assert_eq!(
            rt.db.pty_agent("t-ctx").unwrap().unwrap().pending_tasks,
            vec![screen_task]
        );

        rt.shutdown().await;
    }

    /// Registers a hooked agent of this engine over a sleeping PTY.
    #[cfg(unix)]
    async fn tasked_agent(
        dir: &std::path::Path,
        terminal_id: &str,
        engine: &str,
        claude_tasks: Option<ClaudeTaskTail>,
    ) -> Arc<crate::runtime::HyprlayerRuntime> {
        let rt = super::super::test_runtime(dir).await;
        let pty = crate::terminal::PtySession::spawn(crate::terminal::SpawnTerminal {
            shell: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: dir.to_path_buf(),
            cols: 80,
            rows: 24,
            env: Vec::new(),
            workstream_id: "w1".into(),
        })
        .unwrap();
        let mut initial = agent(PtyAgentState::Working);
        initial.terminal_id = terminal_id.into();
        initial.engine_id = engine.into();
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: pty,
            token: None,
            remote: None,
            record: None,
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks,
        });
        rt
    }

    #[cfg(unix)]
    fn hook(event: &str, tool: Option<&str>, target: Option<&str>) -> AgentSignal {
        AgentSignal {
            event: event.into(),
            session_id: (event == "SessionStart").then(|| "s1".into()),
            tool_name: tool.map(str::to_string),
            tool_target: target.map(str::to_string),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    fn state_of(agents: &PtyAgents, terminal_id: &str) -> PtyAgentState {
        agents.snapshot(terminal_id).unwrap().agent.state
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_answered_startup_prompt_lets_session_start_idle_it() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let mut initial = agent(PtyAgentState::Starting);
        initial.terminal_id = "t-start".into();
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: sleeping_pty(dir.path(), "w1"),
            token: None,
            remote: None,
            record: None,
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        let agents = &rt.pty_agents;
        agents.startup_prompt("t-start", true);
        assert_eq!(
            state_of(agents, "t-start"),
            PtyAgentState::AwaitingPermission
        );
        let ask = agents.snapshot("t-start").unwrap().ask;
        agents.answered("t-start", ask);
        agents.apply("t-start", &hook("SessionStart", None, None));
        assert_eq!(
            state_of(agents, "t-start"),
            PtyAgentState::Idle,
            "an agent at its input box after the startup prompt reads idle, so its first prompt pastes"
        );
        rt.shutdown().await;
    }

    /// A claude over a PTY that shows a permission prompt until a line is typed, then `after`.
    #[cfg(unix)]
    async fn prompted_claude(
        dir: &std::path::Path,
        terminal_id: &str,
        after: &str,
    ) -> Arc<crate::runtime::HyprlayerRuntime> {
        let rt = super::super::test_runtime(dir).await;
        let rule = "─".repeat(40);
        let script = format!(
            "printf 'Bash command\\r\\n  sleep 40\\r\\nDo you want to proceed?\\r\\n\
             ❯ 1. Yes\\r\\n  2. No\\r\\nEsc to cancel\\r\\n'; read x; printf '\\033[2J'; \
             box() {{ printf '\\033[3;1H{rule}\\r\\n❯ \\r\\n{rule}\\r\\n'; }}; {after}"
        );
        let pty = crate::terminal::PtySession::spawn(crate::terminal::SpawnTerminal {
            shell: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), script],
            cwd: dir.to_path_buf(),
            cols: 80,
            rows: 24,
            env: Vec::new(),
            workstream_id: "w1".into(),
        })
        .unwrap();
        let mut initial = agent(PtyAgentState::Working);
        initial.terminal_id = terminal_id.into();
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: pty,
            token: None,
            remote: None,
            record: None,
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        rt.pty_agents.apply(
            terminal_id,
            &hook("PreToolUse", Some("Bash"), Some("sleep 40")),
        );
        rt.pty_agents.apply(
            terminal_id,
            &hook("PermissionRequest", Some("Bash"), Some("sleep 40")),
        );
        rt
    }

    /// Presses Enter on the prompt, as a person does, and waits up to `within` for `want`.
    #[cfg(unix)]
    async fn answer_and_wait(
        rt: &crate::runtime::HyprlayerRuntime,
        terminal_id: &str,
        want: PtyAgentState,
        within: Duration,
    ) -> PtyAgentState {
        let session = rt.pty_agents.snapshot(terminal_id).unwrap().session;
        let shown = Instant::now() + Duration::from_secs(5);
        while !session
            .screen()
            .rows()
            .is_some_and(|rows| rows.iter().any(|r| r.contains("Esc to cancel")))
            && Instant::now() < shown
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        session.write_input(b"\r").unwrap();
        rt.pty_agents.note_input(terminal_id);
        let deadline = Instant::now() + within;
        loop {
            let now = state_of(&rt.pty_agents, terminal_id);
            if now == want || Instant::now() >= deadline {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_allowed_call_running_under_the_input_box_reads_working() {
        let dir = tempfile::tempdir().unwrap();
        let rt = prompted_claude(
            dir.path(),
            "t-allowed",
            "i=0; while [ $i -lt 100 ]; do printf '\\033[1;1H* Running %d' $i; box; \
             i=$((i+1)); sleep 0.1; done",
        )
        .await;
        assert_eq!(
            state_of(&rt.pty_agents, "t-allowed"),
            PtyAgentState::AwaitingPermission
        );
        let now = answer_and_wait(
            &rt,
            "t-allowed",
            PtyAgentState::Working,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            now,
            PtyAgentState::Working,
            "the prompt closed and the call runs, though its PostToolUse is 40 s away"
        );
        assert!(rt.pty_agents.snapshot("t-allowed").unwrap().asks.is_empty());
        rt.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_declined_call_back_at_the_input_box_reads_idle() {
        let dir = tempfile::tempdir().unwrap();
        let rt = prompted_claude(
            dir.path(),
            "t-declined",
            "printf '\\033[1;1HInterrupted'; box; sleep 30",
        )
        .await;
        let now = answer_and_wait(
            &rt,
            "t-declined",
            PtyAgentState::Idle,
            Duration::from_secs(6),
        )
        .await;
        assert_eq!(now, PtyAgentState::Idle);
        rt.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn answering_one_ask_leaves_the_next_one_open() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-asks", CLAUDE_ENGINE, None).await;
        let agents = &rt.pty_agents;
        agents.apply(
            "t-asks",
            &hook("PermissionRequest", Some("Bash"), Some("a")),
        );
        let answered_ask = agents.snapshot("t-asks").unwrap().ask;
        agents.apply("t-asks", &hook("PostToolUse", Some("Bash"), Some("a")));
        agents.apply(
            "t-asks",
            &hook("PermissionRequest", Some("Bash"), Some("b")),
        );
        agents.answered("t-asks", answered_ask);
        assert_eq!(
            state_of(agents, "t-asks"),
            PtyAgentState::AwaitingPermission,
            "the next call's ask is still on screen"
        );
        assert_eq!(agents.snapshot("t-asks").unwrap().asks, vec!["Bash"]);
        rt.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_new_session_drops_the_stored_last_reply_and_title() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let ws = rt
            .db
            .insert_workstream(crate::store::NewWorkstream {
                project_path: dir.path().display().to_string(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: dir.path().display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: hyprlayer_models::WorktreeMode::Inplace,
            })
            .unwrap();
        let mut initial = agent(PtyAgentState::Starting);
        initial.terminal_id = "t-clear".into();
        initial.workstream_id = ws.id.clone();
        initial.engine_id = CLAUDE_ENGINE.into();
        initial.provider_session_id = Some("s0".into());
        initial.last_reply = Some("the old conversation's reply".into());
        initial.title = Some("Fix the build".into());
        let record = PtyAgentRow {
            terminal_id: "t-clear".into(),
            workstream_id: ws.id.clone(),
            engine_id: CLAUDE_ENGINE.into(),
            launch: Default::default(),
            spawned_by: None,
            depth: 0,
            mode: None,
            provider_session_id: Some("s0".into()),
            title: initial.title.clone(),
            working: false,
            resumes: 0,
            last_reply: initial.last_reply.clone(),
            last_reply_stale: false,
            status: Default::default(),
            pending_tasks: Vec::new(),
            tasks: None,
        };
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: sleeping_pty(dir.path(), &ws.id),
            token: None,
            remote: None,
            record: Some(record),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        rt.pty_agents
            .apply("t-clear", &hook("SessionStart", None, None));
        rt.pty_agents.flush_store();
        assert_eq!(
            rt.pty_agents.snapshot("t-clear").unwrap().agent.last_reply,
            None
        );
        assert_eq!(
            rt.db.pty_agent("t-clear").unwrap().unwrap().last_reply,
            None,
            "/clear's new session has no reply yet, so a restart must not show the old one"
        );
        assert_eq!(rt.pty_agents.snapshot("t-clear").unwrap().agent.title, None);
        assert_eq!(
            rt.db.pty_agent("t-clear").unwrap().unwrap().title,
            None,
            "/clear's new session is titled from its own first prompt"
        );
        assert!(rt.pty_agents.claim_title("t-clear"));
        rt.shutdown().await;
    }

    /// After codex's `/clear` the old thread's tasks and reply went on showing until the new
    /// thread's first prompt; its app-server's `thread/started` now starts the new session.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_thread_started_in_place_starts_its_session_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-cx", "codex", None).await;
        let agents = &rt.pty_agents;
        agents.apply("t-cx", &started("old"));
        agents.apply("t-cx", &hook("Stop", None, None));
        {
            let mut entries = lock(&agents.entries);
            let agent = &mut entries.get_mut("t-cx").unwrap().agent;
            agent.last_reply = Some("done".into());
            agent.title = Some("Plan three steps".into());
            agent.tasks = Some(TaskProgress {
                done: 1,
                total: 3,
                active: Some("beta".into()),
            });
        }
        agents.thread_started("t-cx", "new");
        let agent = agents.snapshot("t-cx").unwrap().agent;
        assert_eq!(agent.provider_session_id.as_deref(), Some("new"));
        assert_eq!(agent.last_reply, None);
        assert_eq!(agent.tasks, None);
        assert_eq!(agent.title, None);
        assert_eq!(agent.state, PtyAgentState::Idle);
    }

    /// A resumed codex's loaded thread is the one it holds: it idles and keeps what it showed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_resumed_codex_thread_loading_idles_it_and_keeps_its_reply() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-rx", "codex", None).await;
        let agents = &rt.pty_agents;
        let tasks = TaskProgress {
            done: 1,
            total: 2,
            active: None,
        };
        {
            let mut entries = lock(&agents.entries);
            let agent = &mut entries.get_mut("t-rx").unwrap().agent;
            agent.state = PtyAgentState::Starting;
            agent.last_reply = Some("ok2".into());
            agent.tasks = Some(tasks.clone());
        }
        agents.thread_started("t-rx", "p1");
        let agent = agents.snapshot("t-rx").unwrap().agent;
        assert_eq!(agent.state, PtyAgentState::Idle);
        assert_eq!(agent.last_reply.as_deref(), Some("ok2"));
        assert_eq!(agent.tasks, Some(tasks));
        rt.shutdown().await;
    }

    #[cfg(unix)]
    fn started(session: &str) -> AgentSignal {
        AgentSignal {
            event: "SessionStart".into(),
            session_id: Some(session.into()),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    fn context(tokens: u32) -> hyprlayer_models::PtyAgentContext {
        hyprlayer_models::PtyAgentContext {
            tokens,
            window: 200_000,
            percent: Some(1),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_status_report_from_before_clear_leaves_the_new_session_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-sl", CLAUDE_ENGINE, None).await;
        let agents = &rt.pty_agents;
        agents.apply("t-sl", &started("s1"));
        let report = |session: &str, tokens| AgentStatusReport {
            session_id: Some(session.into()),
            context: Some(context(tokens)),
            ..Default::default()
        };
        agents.report_status("t-sl", report("p1", 90_000));
        let status = |agents: &PtyAgents| {
            let agent = agents.snapshot("t-sl").unwrap().agent;
            (agent.provider_session_id, agent.status.context)
        };
        assert_eq!(
            status(agents),
            (Some("s1".into()), None),
            "the old session's report must not take the agent back to it"
        );
        agents.report_status("t-sl", report("s1", 2_000));
        assert_eq!(status(agents), (Some("s1".into()), Some(context(2_000))));
        rt.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_rollout_read_of_the_old_session_lands_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-ro", "codex", None).await;
        let agents = &rt.pty_agents;
        let rollout = dir.path().join("rollout-p1.jsonl");
        std::fs::write(
            &rollout,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":\
             {\"last_token_usage\":{\"total_tokens\":90000},\"model_context_window\":200000}}}\n",
        )
        .unwrap();
        let tail = lock(&agents.entries).get("t-ro").unwrap().rollout.clone();
        let held = lock(&tail);
        agents.apply(
            "t-ro",
            &AgentSignal {
                event: "PostToolUse".into(),
                session_id: Some("p1".into()),
                tool_name: Some("Bash".into()),
                transcript_path: Some(rollout.display().to_string()),
                ..Default::default()
            },
        );
        agents.apply("t-ro", &started("s1"));
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&tail) > 2 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(Arc::strong_count(&tail), 2, "the read never finished");
        assert_eq!(
            agents.snapshot("t-ro").unwrap().agent.status.context,
            None,
            "the old session's token count must not land on the new one"
        );
        rt.shutdown().await;
    }

    /// The listed agent's task progress once the blocking read lands.
    #[cfg(unix)]
    async fn listed_tasks(agents: &PtyAgents, want: Option<(u32, u32)>) -> Option<(u32, u32)> {
        let read = || {
            agents
                .list(None)
                .into_iter()
                .next()
                .and_then(|a| a.tasks)
                .map(|t| (t.done, t.total))
        };
        for _ in 0..100 {
            if read() == want {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        read()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_claude_agents_todo_write_reaches_its_listed_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-claude", CLAUDE_ENGINE, None).await;
        let agents = &rt.pty_agents;
        let transcript = dir.path().join("session.jsonl");
        let signal = |tool: &str| AgentSignal {
            event: "PostToolUse".into(),
            tool_name: Some(tool.into()),
            transcript_path: Some(transcript.display().to_string()),
            ..Default::default()
        };
        agents.apply("t-claude", &signal("TodoWrite"));
        assert_eq!(
            listed_tasks(agents, None).await,
            None,
            "a missing transcript leaves Tasks empty"
        );
        std::fs::write(
            &transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl"),
        )
        .unwrap();
        agents.apply("t-claude", &signal("TodoWrite"));
        assert_eq!(listed_tasks(agents, Some((1, 3))).await, Some((1, 3)));
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        std::io::Write::write_all(
            &mut file,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_done.jsonl").as_bytes(),
        )
        .unwrap();
        agents.apply("t-claude", &signal("TodoWrite"));
        assert_eq!(listed_tasks(agents, Some((3, 3))).await, Some((3, 3)));
        rt.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_update_plan_hook_sets_its_tasks_and_the_next_one_replaces_them() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-codex", "codex", None).await;
        let agents = &rt.pty_agents;
        agents.apply(
            "t-codex",
            &plan_signal(&[
                ("in_progress", "Inspect"),
                ("pending", "Fix"),
                ("pending", "Test"),
            ]),
        );
        assert_eq!(
            listed_progress(agents),
            Some((0, 3, Some("Inspect".into())))
        );
        agents.apply(
            "t-codex",
            &plan_signal(&[("completed", "Inspect"), ("completed", "Fix")]),
        );
        assert_eq!(
            listed_progress(agents),
            Some((2, 2, None)),
            "the whole plan is replaced"
        );
        agents.apply(
            "t-codex",
            &AgentSignal {
                event: "PostToolUse".into(),
                tool_name: Some("update_plan".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            listed_progress(agents),
            Some((2, 2, None)),
            "no plan leaves the last one"
        );
        agents.apply(
            "t-codex",
            &AgentSignal {
                event: "SessionStart".into(),
                session_id: Some("p2".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            listed_progress(agents),
            None,
            "a new session starts with no plan"
        );
        rt.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_plan_is_stored_and_listed_again_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let ws = rt
            .db
            .insert_workstream(crate::store::NewWorkstream {
                project_path: dir.path().display().to_string(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: dir.path().display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: hyprlayer_models::WorktreeMode::Inplace,
            })
            .unwrap();
        let pty = crate::terminal::PtySession::spawn(crate::terminal::SpawnTerminal {
            shell: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: dir.path().to_path_buf(),
            cols: 80,
            rows: 24,
            env: Vec::new(),
            workstream_id: ws.id.clone(),
        })
        .unwrap();
        let mut initial = agent(PtyAgentState::Working);
        initial.terminal_id = "t-kept".into();
        initial.workstream_id = ws.id.clone();
        initial.engine_id = "codex".into();
        let record = PtyAgentRow {
            terminal_id: "t-kept".into(),
            workstream_id: ws.id,
            engine_id: "codex".into(),
            launch: Default::default(),
            spawned_by: None,
            depth: 0,
            mode: None,
            provider_session_id: Some("p1".into()),
            title: None,
            working: true,
            resumes: 0,
            last_reply: None,
            last_reply_stale: false,
            status: Default::default(),
            pending_tasks: Vec::new(),
            tasks: None,
        };
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: pty,
            token: None,
            remote: None,
            record: Some(record),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        rt.pty_agents.apply(
            "t-kept",
            &plan_signal(&[("completed", "Inspect"), ("in_progress", "Fix")]),
        );
        rt.pty_agents.flush_store();
        let kept = Some(TaskProgress {
            done: 1,
            total: 2,
            active: Some("Fix".into()),
        });
        assert_eq!(rt.db.pty_agent("t-kept").unwrap().unwrap().tasks, kept);
        rt.shutdown().await;
        drop(rt);

        let restarted = super::super::test_runtime(dir.path()).await;
        let stopped = restarted
            .agent_control()
            .list_stopped_pty_agents()
            .await
            .unwrap();
        assert_eq!(
            stopped
                .iter()
                .find(|a| a.terminal_id == "t-kept")
                .map(|a| a.tasks.clone()),
            Some(kept)
        );
        restarted.shutdown().await;
    }

    #[cfg(unix)]
    fn plan_signal(steps: &[(&str, &str)]) -> AgentSignal {
        AgentSignal {
            event: "PostToolUse".into(),
            tool_name: Some("update_plan".into()),
            plan: Some(
                steps
                    .iter()
                    .map(|(status, step)| PlanStep {
                        step: step.to_string(),
                        status: status.to_string(),
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    fn listed_progress(agents: &PtyAgents) -> Option<(u32, u32, Option<String>)> {
        agents
            .list(None)
            .into_iter()
            .next()
            .and_then(|a| a.tasks)
            .map(|t| (t.done, t.total, t.active))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_resumed_claude_agents_first_signal_shows_its_task_list() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(
            &transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_resume.jsonl"),
        )
        .unwrap();
        let tail = ClaudeTaskTail::from_existing(&transcript);
        let rt = tasked_agent(dir.path(), "t-resumed", CLAUDE_ENGINE, Some(tail)).await;
        let agents = &rt.pty_agents;
        assert_eq!(
            listed_tasks(agents, None).await,
            None,
            "nothing before a signal"
        );
        agents.apply(
            "t-resumed",
            &AgentSignal {
                event: "UserPromptSubmit".into(),
                transcript_path: Some(transcript.display().to_string()),
                ..Default::default()
            },
        );
        assert_eq!(listed_tasks(agents, Some((2, 3))).await, Some((2, 3)));
        rt.shutdown().await;
    }

    /// A tasks-only change still reaches subscribers: the desktop refetches its list on the event.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_task_list_read_alone_tells_subscribers() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-told", CLAUDE_ENGINE, None).await;
        let agents = &rt.pty_agents;
        let transcript = dir.path().join("session.jsonl");
        let signal = AgentSignal {
            event: "PostToolUse".into(),
            tool_name: Some("TodoWrite".into()),
            transcript_path: Some(transcript.display().to_string()),
            ..Default::default()
        };
        agents.apply("t-told", &signal);
        tokio::time::sleep(ACTIVITY_THROTTLE + Duration::from_millis(100)).await;
        let mut events = rt.subscribe();
        std::fs::write(
            &transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl"),
        )
        .unwrap();
        agents.apply("t-told", &signal);
        let told = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match events.recv().await {
                    Ok(RuntimeEvent::PtyAgentChanged { terminal_id, .. })
                        if terminal_id == "t-told" =>
                    {
                        return agents.snapshot("t-told").and_then(|s| s.agent.tasks);
                    }
                    Ok(_) => {}
                    Err(e) => panic!("events: {e}"),
                }
            }
        })
        .await
        .expect("the tasks change is published, though the signal itself changed nothing");
        assert_eq!(told.map(|t| (t.done, t.total)), Some((1, 3)));
        rt.shutdown().await;
    }

    #[cfg(unix)]
    fn sleeping_pty(dir: &std::path::Path, ws: &str) -> Arc<crate::terminal::PtySession> {
        crate::terminal::PtySession::spawn(crate::terminal::SpawnTerminal {
            shell: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: dir.to_path_buf(),
            cols: 80,
            rows: 24,
            env: Vec::new(),
            workstream_id: ws.into(),
        })
        .unwrap()
    }

    /// resume.rs's relaunch with `resume == false` drops the plan in memory and upserts the row
    /// with `tasks: None`; the stored row (and so the stopped list after a restart) must drop it too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fresh_relaunch_stores_no_plan() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let ws = rt
            .db
            .insert_workstream(crate::store::NewWorkstream {
                project_path: dir.path().display().to_string(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: dir.path().display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: hyprlayer_models::WorktreeMode::Inplace,
            })
            .unwrap();
        let mut initial = agent(PtyAgentState::Working);
        initial.terminal_id = "t-fresh".into();
        initial.workstream_id = ws.id.clone();
        initial.engine_id = "codex".into();
        let record = PtyAgentRow {
            terminal_id: "t-fresh".into(),
            workstream_id: ws.id.clone(),
            engine_id: "codex".into(),
            launch: Default::default(),
            spawned_by: None,
            depth: 0,
            mode: None,
            provider_session_id: Some("p1".into()),
            title: None,
            working: true,
            resumes: 0,
            last_reply: None,
            last_reply_stale: false,
            status: Default::default(),
            pending_tasks: Vec::new(),
            tasks: None,
        };
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial.clone(),
            session: sleeping_pty(dir.path(), &ws.id),
            token: None,
            remote: None,
            record: Some(record),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        rt.pty_agents.apply(
            "t-fresh",
            &plan_signal(&[("completed", "Inspect"), ("in_progress", "Fix")]),
        );
        rt.pty_agents.flush_store();
        rt.shutdown().await;
        drop(rt);

        // Server 2: the user relaunches it; its conversation is gone, so resume.rs builds the row
        // with resume == false: no session id for codex, `tasks: row.tasks.filter(|_| resume)`.
        let rt = super::super::test_runtime(dir.path()).await;
        let stored = rt.db.pty_agent("t-fresh").unwrap().unwrap();
        let fresh_row = PtyAgentRow {
            provider_session_id: None,
            last_reply: None,
            tasks: stored.tasks.clone().filter(|_| false),
            ..stored
        };
        let mut fresh = initial.clone();
        fresh.provider_session_id = None;
        fresh.state = PtyAgentState::Starting;
        fresh.tasks = None;
        rt.pty_agents.register(PtyLaunchEntry {
            agent: fresh,
            session: sleeping_pty(dir.path(), &ws.id),
            token: None,
            remote: None,
            record: Some(PtyAgentRow {
                launch: Default::default(),
                ..fresh_row
            }),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        rt.pty_agents.flush_store();
        let listed_live = listed_progress(&rt.pty_agents);
        let stored_after_relaunch = rt.db.pty_agent("t-fresh").unwrap().unwrap().tasks;
        rt.shutdown().await;
        drop(rt);

        let rt = super::super::test_runtime(dir.path()).await;
        let stopped = rt
            .agent_control()
            .list_stopped_pty_agents()
            .await
            .unwrap()
            .into_iter()
            .find(|a| a.terminal_id == "t-fresh")
            .and_then(|a| a.tasks)
            .map(|t| (t.done, t.total));
        rt.shutdown().await;
        assert_eq!(listed_live, None);
        assert_eq!(
            stored_after_relaunch, None,
            "the fresh start's row still holds the old plan"
        );
        assert_eq!(
            stopped, None,
            "the stopped list shows the old conversation's plan"
        );
    }

    /// A resumed claude agent seeded with a stored list whose transcript holds no list must not
    /// keep showing the stored list once its backlog is folded.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_resumed_claude_agent_shows_its_transcripts_list_over_the_stored_one() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(
            &transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_no_tasks.jsonl"),
        )
        .unwrap();
        let tail = ClaudeTaskTail::from_existing(&transcript);
        let rt = super::super::test_runtime(dir.path()).await;
        let mut initial = agent(PtyAgentState::Starting);
        initial.terminal_id = "t-seeded".into();
        initial.engine_id = CLAUDE_ENGINE.into();
        // terminals.rs: `tasks: resume_of.as_ref().and_then(|row| row.tasks.clone())`
        initial.tasks = Some(TaskProgress {
            done: 1,
            total: 3,
            active: Some("Old".into()),
        });
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: sleeping_pty(dir.path(), "w1"),
            token: None,
            remote: None,
            record: None,
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: Some(tail),
        });
        let agents = &rt.pty_agents;
        agents.apply(
            "t-seeded",
            &AgentSignal {
                event: "UserPromptSubmit".into(),
                transcript_path: Some(transcript.display().to_string()),
                ..Default::default()
            },
        );
        let after = listed_tasks(agents, None).await;
        rt.shutdown().await;
        assert_eq!(
            after, None,
            "the backlog has no list, yet the stored one stays"
        );
    }

    /// launch_agent's order on a resume: the tail takes EOF, the entry registers, and only then
    /// can the new process run a turn, since a hook for an unregistered terminal is dropped and
    /// the first prompt pastes after `register`. What lands past EOF is the replaced PTY's, which
    /// a Restart keeps running until the launch returns (#427), and the whole-list read shows it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_resumed_claude_tail_sees_what_lands_past_its_end_and_nothing_lands_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(
            &transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl"),
        )
        .unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let agents = &rt.pty_agents;
        let tail = ClaudeTaskTail::from_existing(&transcript);
        let stop = AgentSignal {
            event: "Stop".into(),
            session_id: Some("p1".into()),
            transcript_path: Some(transcript.display().to_string()),
            ..Default::default()
        };
        agents.apply("t-resume", &stop);
        assert!(
            agents.snapshot("t-resume").is_none(),
            "a hook before register lands nowhere"
        );
        let mut initial = agent(PtyAgentState::Starting);
        initial.terminal_id = "t-resume".into();
        initial.engine_id = CLAUDE_ENGINE.into();
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial,
            session: sleeping_pty(dir.path(), "w1"),
            token: None,
            remote: None,
            record: None,
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: Some(tail),
        });
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        std::io::Write::write_all(
            &mut file,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_done.jsonl").as_bytes(),
        )
        .unwrap();
        agents.apply("t-resume", &stop);
        let after = listed_tasks(agents, Some((3, 3))).await;
        rt.shutdown().await;
        assert_eq!(after, Some((3, 3)));
    }

    /// A transcript read that started before a `/clear`'s SessionStart lands after it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_for_the_last_session_lands_nowhere_after_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-race", CLAUDE_ENGINE, None).await;
        let agents = &rt.pty_agents;
        let transcript = dir.path().join("old.jsonl");
        std::fs::write(
            &transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl"),
        )
        .unwrap();
        agents.apply(
            "t-race",
            &AgentSignal {
                event: "SessionStart".into(),
                session_id: Some("s1".into()),
                ..Default::default()
            },
        );
        let tail = lock(&agents.entries)
            .get("t-race")
            .unwrap()
            .claude_tasks
            .clone();
        let held = tail.lock().unwrap();
        agents.apply(
            "t-race",
            &AgentSignal {
                event: "PostToolUse".into(),
                tool_name: Some("TodoWrite".into()),
                session_id: Some("s1".into()),
                transcript_path: Some(transcript.display().to_string()),
                ..Default::default()
            },
        );
        agents.apply(
            "t-race",
            &AgentSignal {
                event: "SessionStart".into(),
                session_id: Some("s2".into()),
                ..Default::default()
            },
        );
        assert_eq!(listed_progress(agents), None);
        drop(held);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let after = listed_progress(agents).map(|(d, t, _)| (d, t));
        rt.shutdown().await;
        assert_eq!(after, None, "session s1's list shows on session s2");
    }

    /// A hook from before `/clear` that the server folds after the new SessionStart names the
    /// old session and the old transcript.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_late_hook_from_the_last_session_reads_nothing_into_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-late", CLAUDE_ENGINE, None).await;
        let agents = &rt.pty_agents;
        let transcript = dir.path().join("old.jsonl");
        std::fs::write(
            &transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl"),
        )
        .unwrap();
        agents.apply("t-late", &started("s1"));
        agents.apply("t-late", &started("s2"));
        agents.apply(
            "t-late",
            &AgentSignal {
                event: "PostToolUse".into(),
                tool_name: Some("TodoWrite".into()),
                session_id: Some("s1".into()),
                transcript_path: Some(transcript.display().to_string()),
                ..Default::default()
            },
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        let after = listed_progress(agents).map(|(d, t, _)| (d, t));
        rt.shutdown().await;
        assert_eq!(after, None, "session s1's transcript shows on session s2");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_late_codex_plan_from_the_last_session_leaves_the_new_one_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-plan", "codex", None).await;
        let agents = &rt.pty_agents;
        agents.apply("t-plan", &started("p2"));
        agents.apply(
            "t-plan",
            &AgentSignal {
                session_id: Some("p1".into()),
                ..plan_signal(&[("in_progress", "Inspect"), ("pending", "Fix")])
            },
        );
        assert_eq!(
            listed_progress(agents),
            None,
            "session p1's plan shows on session p2"
        );
        agents.apply(
            "t-plan",
            &AgentSignal {
                session_id: Some("p2".into()),
                ..plan_signal(&[("in_progress", "Ship")])
            },
        );
        assert_eq!(listed_progress(agents), Some((0, 1, Some("Ship".into()))));
        rt.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_late_codex_hook_from_the_last_session_reads_no_rollout_into_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-late-ro", "codex", None).await;
        let agents = &rt.pty_agents;
        let rollout = dir.path().join("rollout-p1.jsonl");
        std::fs::write(
            &rollout,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":\
             {\"last_token_usage\":{\"total_tokens\":90000},\"model_context_window\":200000}}}\n",
        )
        .unwrap();
        agents.apply("t-late-ro", &started("p2"));
        agents.apply(
            "t-late-ro",
            &AgentSignal {
                event: "PostToolUse".into(),
                session_id: Some("p1".into()),
                tool_name: Some("Bash".into()),
                transcript_path: Some(rollout.display().to_string()),
                ..Default::default()
            },
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        let context = agents.snapshot("t-late-ro").unwrap().agent.status.context;
        rt.shutdown().await;
        assert_eq!(
            context, None,
            "session p1's token count shows on session p2"
        );
    }

    /// claude keeps its session id on a fresh relaunch (resume.rs: `filter(|_| resume || claude)`),
    /// so its SessionStart changes nothing and the old list stays in the row; the next server
    /// resumes that id and seeds the list from the row.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fresh_claude_relaunch_shows_no_old_list_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let ws = rt
            .db
            .insert_workstream(crate::store::NewWorkstream {
                project_path: dir.path().display().to_string(),
                title: "main".into(),
                slug: "main".into(),
                branch: "main".into(),
                worktree_path: dir.path().display().to_string(),
                base_branch: "origin/main".into(),
                worktree_mode: hyprlayer_models::WorktreeMode::Inplace,
            })
            .unwrap();
        let old = dir.path().join("old.jsonl");
        std::fs::write(
            &old,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl"),
        )
        .unwrap();
        let mut initial = agent(PtyAgentState::Idle);
        initial.terminal_id = "t-cl".into();
        initial.workstream_id = ws.id.clone();
        initial.engine_id = CLAUDE_ENGINE.into();
        let record = PtyAgentRow {
            terminal_id: "t-cl".into(),
            workstream_id: ws.id.clone(),
            engine_id: CLAUDE_ENGINE.into(),
            launch: Default::default(),
            spawned_by: None,
            depth: 0,
            mode: None,
            provider_session_id: Some("p1".into()),
            title: None,
            working: false,
            resumes: 0,
            last_reply: None,
            last_reply_stale: false,
            status: Default::default(),
            pending_tasks: Vec::new(),
            tasks: None,
        };
        rt.pty_agents.register(PtyLaunchEntry {
            agent: initial.clone(),
            session: sleeping_pty(dir.path(), &ws.id),
            token: None,
            remote: None,
            record: Some(record),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        rt.pty_agents.apply(
            "t-cl",
            &AgentSignal {
                event: "Stop".into(),
                session_id: Some("p1".into()),
                transcript_path: Some(old.display().to_string()),
                ..Default::default()
            },
        );
        assert_eq!(
            listed_tasks(&rt.pty_agents, Some((1, 3))).await,
            Some((1, 3))
        );
        rt.pty_agents.flush_store();
        rt.shutdown().await;
        drop(rt);

        // Server 2: relaunch with resume == false; claude keeps p1.
        let rt = super::super::test_runtime(dir.path()).await;
        let stored = rt.db.pty_agent("t-cl").unwrap().unwrap();
        let fresh_row = PtyAgentRow {
            last_reply: None,
            tasks: None,
            ..stored
        };
        let mut fresh = initial.clone();
        fresh.state = PtyAgentState::Starting;
        fresh.tasks = None;
        rt.pty_agents.register(PtyLaunchEntry {
            agent: fresh,
            session: sleeping_pty(dir.path(), &ws.id),
            token: None,
            remote: None,
            record: Some(fresh_row),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: None,
        });
        rt.pty_agents.apply(
            "t-cl",
            &AgentSignal {
                event: "SessionStart".into(),
                session_id: Some("p1".into()),
                ..Default::default()
            },
        );
        rt.pty_agents.flush_store();
        let row = rt.db.pty_agent("t-cl").unwrap().unwrap();
        rt.shutdown().await;
        drop(rt);

        // Server 3: p1's new transcript has no list; resume seeds from the row (terminals.rs).
        let fresh_transcript = dir.path().join("p1.jsonl");
        std::fs::write(
            &fresh_transcript,
            include_str!("../../../tests/fixtures/pty_tasks/claude_no_tasks.jsonl"),
        )
        .unwrap();
        let rt = super::super::test_runtime(dir.path()).await;
        let mut resumed = initial.clone();
        resumed.tasks = row.tasks.clone();
        rt.pty_agents.register(PtyLaunchEntry {
            agent: resumed,
            session: sleeping_pty(dir.path(), &ws.id),
            token: None,
            remote: None,
            record: Some(row),
            nudge_owed: false,
            mode_held: true,
            dead_task_ids: HashSet::new(),
            claude_tasks: Some(ClaudeTaskTail::from_existing(&fresh_transcript)),
        });
        rt.pty_agents.apply(
            "t-cl",
            &AgentSignal {
                event: "UserPromptSubmit".into(),
                session_id: Some("p1".into()),
                transcript_path: Some(fresh_transcript.display().to_string()),
                ..Default::default()
            },
        );
        let after = listed_tasks(&rt.pty_agents, None).await;
        rt.shutdown().await;
        assert_eq!(
            after, None,
            "the old conversation's list shows on the fresh one"
        );
    }

    /// A new claude session whose transcript folds to the progress the old one last reported.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_new_claude_session_with_the_same_progress_shows_it() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-claude", CLAUDE_ENGINE, None).await;
        let agents = &rt.pty_agents;
        let old = dir.path().join("old.jsonl");
        let new = dir.path().join("new.jsonl");
        let fixture =
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_in_progress.jsonl");
        let signal = |event: &str, session: &str, path: &std::path::Path| AgentSignal {
            event: event.into(),
            session_id: Some(session.into()),
            tool_name: (event == "PostToolUse").then(|| "TodoWrite".into()),
            transcript_path: Some(path.display().to_string()),
            ..Default::default()
        };
        std::fs::write(&old, fixture).unwrap();
        agents.apply("t-claude", &signal("SessionStart", "p1", &old));
        agents.apply("t-claude", &signal("PostToolUse", "p1", &old));
        assert_eq!(listed_tasks(agents, Some((1, 3))).await, Some((1, 3)));
        // A forked or TUI-resumed session: a new id, and a new file holding the same history.
        std::fs::write(&new, fixture).unwrap();
        agents.apply("t-claude", &signal("SessionStart", "p2", &new));
        assert_eq!(
            listed_tasks(agents, None).await,
            None,
            "a new session starts empty"
        );
        agents.apply("t-claude", &signal("UserPromptSubmit", "p2", &new));
        agents.apply("t-claude", &signal("PostToolUse", "p2", &new));
        agents.apply("t-claude", &signal("Stop", "p2", &new));
        let got = listed_tasks(agents, Some((1, 3))).await;
        let mut file = std::fs::OpenOptions::new().append(true).open(&new).unwrap();
        std::io::Write::write_all(
            &mut file,
            include_str!("../../../tests/fixtures/pty_tasks/claude_todo_done.jsonl").as_bytes(),
        )
        .unwrap();
        agents.apply("t-claude", &signal("PostToolUse", "p2", &new));
        assert_eq!(
            got,
            Some((1, 3)),
            "the new session's transcript holds a 1/3 list"
        );
        rt.shutdown().await;
    }

    /// codex's empty `update_plan` means the same to a PTY agent as to a native chat: nothing.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_empty_codex_plan_leaves_the_list_in_a_pty_agent_and_a_native_chat() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tasked_agent(dir.path(), "t-codex", "codex", None).await;
        let agents = &rt.pty_agents;
        agents.apply(
            "t-codex",
            &plan_signal(&[("completed", "A"), ("in_progress", "B")]),
        );
        agents.apply("t-codex", &plan_signal(&[]));
        assert_eq!(listed_progress(agents), Some((1, 2, Some("B".into()))));
        rt.shutdown().await;

        let mut native = EventFold::default();
        for plan in [
            serde_json::json!({"plan": [{"step": "A", "status": "completed"}, {"step": "B", "status": "in_progress"}]}),
            serde_json::json!({"plan": []}),
        ] {
            plan_events(&plan).iter().for_each(|event| {
                native.apply(event);
            });
        }
        assert_eq!(
            native.tasks().progress().map(|t| (t.done, t.total)),
            Some((1, 2))
        );
    }
}
