//! Server-launched PTY agents: hook signals folded into state, broadcast as `PtyAgentChanged`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use hyprlayer_models::{
    ActionKind, AgentCaller, AgentSignal, AgentStatusReport, AgentTask, Asking, PermissionDecision,
    PermissionMode, PlanStep, PtyAgent, PtyAgentState, PtyAgentStatus, RuntimeEvent, TaskProgress,
    UiRequest,
};
use tokio::sync::broadcast;

use super::TokenGuard;
use super::codex_remote::CodexRemote;
use super::links::AgentLinks;
use super::permission_holds::{self, Call, HeldAsk, Hold};
use super::pty_controls::{
    codex_dialog, codex_open_elsewhere, codex_ready, covered, folder_trust, footer_mode, ready,
};
use crate::codex::protocol::{is_auto_reviewer, plan_events};
use crate::runtime::HyprlayerRuntime;
use crate::runtime::terminal_registry::TerminalRegistry;
use crate::store::{Db, PtyAgentRow, PtyAgentSync, now_ms};
use crate::task_list::EventFold;
use crate::terminal::screen::Screen;
use crate::terminal::{PtySession, RingReader};
use crate::tool_actions::ActionRun;

pub(crate) const CLAUDE_ENGINE: &str = "claude-code";
pub(crate) const CODEX_ENGINE: &str = "codex";
/// How long a resumed embedded codex gets to show its composer, past an update or hook prompt.
const COMPOSER_WAIT: Duration = Duration::from_secs(600);
const COMPOSER_POLL: Duration = Duration::from_millis(250);
const DEFERRED_ASK_POLL: Duration = Duration::from_millis(100);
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
/// Past `CodexRemote`'s SIGKILL and the PTY's drain, so only a process the kernel can't end outlasts it.
const LET_GO_WAIT: Duration = Duration::from_secs(10);
/// How long a crashed server's app-servers, killed at startup, get to exit before the restore.
const REAPED_EXIT_WAIT: Duration = Duration::from_secs(2);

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
    pub has_hyprlayer_mcp: bool,
    /// Pre-restart background task ids already dead before this process started.
    pub dead_task_ids: HashSet<String>,
    /// Incremental Claude transcript reader, seeded at EOF on resume.
    pub claude_tasks: Option<crate::claude::task_log::ClaudeTaskTail>,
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
    turn_id: Option<String>,
    /// Bumps each time it starts asking, so a queued ask notice can tell its ask was answered.
    ask: u64,
    last_turn_at: Option<f64>,
    /// The last reply whole; `agent.last_reply` holds it cut to `LAST_REPLY_BYTES`.
    reply: Option<String>,
    /// The tools whose asks are open, so only one of their own `PostToolUse`s ends an ask.
    asks: Vec<ToolKey>,
    approvals_reviewer: Option<String>,
    deferred_asks: Vec<ToolKey>,
    deferred_watch: bool,
    run: ActionRun,
    /// `Some` while a settle task runs; each input re-arms it rather than spawning another.
    settle: Option<SettleArm>,
    emitted_at: Option<Instant>,
    trailing: bool,
    /// An agent's paste the hooks haven't acknowledged yet; until then the agent reads as working.
    prompt_owed_until: Option<Instant>,
    holds: Vec<Hold>,
    /// At a prompt it shows before its first turn, as its folder-trust one: the state the prompt
    /// covers, which an answer goes back to.
    startup_prompt: Option<PtyAgentState>,
    /// While a title is being generated, so a later prompt doesn't start a second.
    title_busy: bool,
    title_tries: u8,
    /// Shared with the blocking reader, which holds it for the whole read so reads stay in order.
    rollout: Arc<Mutex<crate::codex::rollout::RolloutTail>>,
    /// Hooked claude only: incremental background-task reader over the session `.jsonl`.
    claude_tasks: Arc<Mutex<crate::claude::task_log::ClaudeTaskTail>>,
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
    has_hyprlayer_mcp: bool,
    /// True when `provider_session_id` came from fallback brain capture rather than the agent's
    /// own launch flags, hooks, or statusLine, so an authoritative report can override it.
    session_id_captured: bool,
    /// Held only to revoke on drop, when the entry goes.
    _token: Option<TokenGuard>,
}

/// A tool call as its hooks name it: `PermissionRequest` carries no tool-use id to match on.
type ToolKey = (String, Option<String>);

fn called((tool, target): &ToolKey) -> String {
    match target {
        Some(target) => format!("{tool} {target}"),
        None => tool.clone(),
    }
}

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
    runtime: Weak<HyprlayerRuntime>,
    launch_root: PathBuf,
    store: PtyStore,
    /// Stopped `(terminal_id, provider_session_id)` pairs whose transcript held no reply,
    /// so repeated `list_stopped_pty_agents` calls skip re-scanning disk until resumed.
    empty_reply_cache: Mutex<HashSet<(String, String)>>,
    /// Set once the server stops: exits after it are the server's, so their rows stay to resume.
    stopping: AtomicBool,
    /// Stored agents ended on purpose, newest last, so a later message says why it can't resume.
    ended: Mutex<VecDeque<(String, Ended)>>,
    /// Ended codexes until they exit: each holds its thread's writer lock until then.
    holders: Mutex<Vec<Holder>>,
}

/// codex (0.174) takes `$CODEX_HOME/thread-writer-locks/<thread>.lock` with `flock` in whichever
/// process loads the thread: the app-server of a TUI over `--remote`, or an embedded TUI itself. A
/// resume that loads it while another process still holds it lands on "This conversation is open
/// in another app".
#[derive(Clone)]
struct Holder {
    thread: String,
    session: Arc<PtySession>,
    remote: Option<Arc<CodexRemote>>,
}

impl Holder {
    fn of(entry: &Entry) -> Option<Self> {
        let remote = entry.remote.clone();
        let thread = entry
            .agent
            .provider_session_id
            .clone()
            .or_else(|| remote.as_ref().and_then(|r| r.thread_id()))?;
        (entry.agent.engine_id == CODEX_ENGINE).then(|| Self {
            thread,
            session: entry.session.clone(),
            remote,
        })
    }

    fn gone(&self) -> bool {
        self.session.released() && self.remote.as_ref().is_none_or(|r| r.has_exited())
    }

    async fn exited(&self) {
        self.session.wait_exited().await;
        if let Some(remote) = &self.remote {
            remote.wait_exited().await;
        }
    }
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
    pub held: Option<HeldAsk>,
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
        runtime: Weak<HyprlayerRuntime>,
    ) -> Self {
        let launch_root = app_data_dir.join("agent-control").join("launch");
        if let Err(e) = std::fs::remove_dir_all(&launch_root)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("could not prune {}: {e}", launch_root.display());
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
            runtime,
            launch_root,
            store: PtyStore::spawn(db),
            empty_reply_cache: Mutex::new(HashSet::new()),
            stopping: AtomicBool::new(false),
            ended: Mutex::new(VecDeque::new()),
            holders: Mutex::new(Vec::new()),
        }
    }

    /// Before a launch resumes `thread`: every ended codex that held it has exited, so the
    /// resume's own process can take its writer lock.
    pub(crate) async fn let_go(&self, thread: &str) {
        let held: Vec<Holder> = {
            let mut holders = lock(&self.holders);
            holders.retain(|h| !h.gone());
            holders
                .iter()
                .filter(|h| h.thread == thread)
                .cloned()
                .collect()
        };
        for holder in held {
            if tokio::time::timeout(LET_GO_WAIT, holder.exited())
                .await
                .is_err()
            {
                tracing::warn!(
                    "codex thread {thread}: an ended codex still held it after {LET_GO_WAIT:?}"
                );
            }
        }
    }

    pub(crate) fn mark_ended(&self, terminal_id: &str, why: Ended) {
        let mut ended = lock(&self.ended);
        ended.retain(|(id, _)| id != terminal_id);
        ended.push_back((terminal_id.to_string(), why));
        let over = ended.len().saturating_sub(ENDED_KEPT);
        ended.drain(..over);
    }

    pub(crate) fn has_hyprlayer_mcp(&self, terminal_id: &str) -> bool {
        lock(&self.entries)
            .get(terminal_id)
            .is_some_and(|entry| entry.has_hyprlayer_mcp)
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
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
            builder.mode(0o700);
            options.mode(0o600);
            builder.create(dir)?;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            let mut file = options.open(&path)?;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
            std::io::Write::write_all(&mut file, contents)?;
            Ok(path)
        }
        #[cfg(not(unix))]
        {
            builder.create(dir)?;
            std::io::Write::write_all(&mut options.open(&path)?, contents)?;
            Ok(path)
        }
    }

    /// Links `<launch dir>/<rel>` to the directory `target`, replacing a link left there.
    pub(crate) fn link_launch_subpath(
        &self,
        terminal_id: &str,
        rel: &Path,
        target: &Path,
    ) -> std::io::Result<PathBuf> {
        let link = self.launch_root.join(terminal_id).join(rel);
        let dir = link.parent().expect("launch subpath has a parent");
        std::fs::create_dir_all(dir)?;
        if std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
            if cfg!(windows) {
                std::fs::remove_dir(&link)?;
            } else {
                std::fs::remove_file(&link)?;
            }
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, &link)?;
        // A directory symlink needs Developer Mode or admin rights; a junction needs neither.
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(target, &link)
            .or_else(|_| junction::create(target, &link))?;
        Ok(link)
    }

    /// A fresh dir under the launch root, so a relaunch never shares one with the exit it follows.
    pub(crate) fn chat_launch_dir(&self) -> PathBuf {
        self.launch_root
            .join(format!("chat-{}", uuid::Uuid::new_v4()))
    }

    pub(crate) fn remove_launch_dir(&self, terminal_id: &str) {
        let dir = self.launch_root.join(terminal_id);
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("could not remove {}: {e}", dir.display());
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
            has_hyprlayer_mcp,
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
            let last_turn_at = agent.turn_started_at;
            let entry = entries.entry(terminal_id.clone()).or_insert(Entry {
                agent,
                session,
                signals: 0,
                turn: 0,
                turn_id: None,
                ask: 0,
                last_turn_at,
                reply: None,
                asks: Vec::new(),
                approvals_reviewer: None,
                deferred_asks: Vec::new(),
                deferred_watch: false,
                run: ActionRun::default(),
                settle: None,
                emitted_at: None,
                trailing: false,
                prompt_owed_until: None,
                holds: Vec::new(),
                startup_prompt: None,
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
                has_hyprlayer_mcp,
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
        if let Some(holder) = Holder::of(&entry).filter(|h| !h.gone()) {
            let mut holders = lock(&self.holders);
            holders.retain(|h| !h.gone());
            holders.push(holder);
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
        // An agent that ended on its own keeps its row and its spawner, so its tab's Restart (or
        // its spawner's message) resumes it; only closing the tab or killing it drops them.
        match entry.saved {
            Some(_) => self.store.send(StoreOp::Exited(terminal_id.to_string())),
            None => self.links.unlink(terminal_id),
        }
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

    pub(crate) fn watch_entries(&self) -> Vec<crate::watch::WatchPtyInput> {
        lock(&self.entries)
            .values()
            .filter(|e| e.agent.hooked)
            .map(|e| crate::watch::WatchPtyInput {
                agent: e.agent.clone(),
                ask_seq: e.ask,
                last_turn_at: e.last_turn_at,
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
                held: e
                    .holds
                    .iter()
                    .find(|h| h.live())
                    .map(|h| h.ask_view.clone()),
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
    pub(crate) fn stop_app_servers(&self, until: Option<Instant>) {
        let remotes: Vec<Arc<CodexRemote>> = lock(&self.entries)
            .values()
            .filter_map(|e| e.remote.clone())
            .collect();
        for remote in &remotes {
            remote.stop();
        }
        let deadline = until.unwrap_or_else(|| Instant::now() + APP_SERVER_GRACE);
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
    pub(crate) fn answered(self: &Arc<Self>, terminal_id: &str, ask: u64, hold: Option<&str>) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return;
        };
        let more_open = entry.remote.as_ref().map_or(entry.asks.len() > 1, |r| {
            r.has_open_approval(entry.ask, hold)
        });
        if entry.ask != ask || !asking(entry.agent.state) || more_open {
            return;
        }
        let before = entry.agent.clone();
        close_ask(entry);
        self.publish(entry, terminal_id, &before);
    }

    pub(crate) fn hold_permission(
        &self,
        terminal_id: &str,
        tool: String,
        target: Option<String>,
        input: serde_json::Value,
    ) -> Option<(String, tokio::sync::oneshot::Receiver<PermissionDecision>)> {
        if !permission_holds::holds(&tool) {
            return None;
        }
        let mut entries = lock(&self.entries);
        let entry = entries
            .get_mut(terminal_id)
            .filter(|e| asking(e.agent.state))?;
        let (hold, decided) = Hold::open(entry.ask, Call { tool, target }, input);
        let id = hold.id().to_string();
        entry.holds.push(hold);
        Some((id, decided))
    }

    pub(crate) fn decide(&self, terminal_id: &str, id: &str, decision: PermissionDecision) -> bool {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return false;
        };
        let Some(at) = entry.holds.iter().position(|h| h.id() == id) else {
            return false;
        };
        entry.holds.remove(at).decide(decision)
    }

    pub(crate) fn release_hold(&self, terminal_id: &str, id: &str) {
        if let Some(entry) = lock(&self.entries).get_mut(terminal_id) {
            entry.holds.retain(|h| h.id() != id);
        }
    }

    pub(crate) fn prompt_gone(self: &Arc<Self>, terminal_id: &str) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return;
        };
        if !asking(entry.agent.state) {
            return;
        }
        let before = entry.agent.clone();
        close_ask(entry);
        self.publish(entry, terminal_id, &before);
    }

    #[cfg(unix)]
    pub(crate) fn remote_turn_ended(self: &Arc<Self>, terminal_id: &str, turn_id: &str) {
        let stale = lock(&self.entries).get(terminal_id).is_none_or(|e| {
            e.turn_id.as_deref() != Some(turn_id) || e.agent.state == PtyAgentState::Idle
        });
        if stale {
            return;
        }
        tracing::warn!("terminal {terminal_id}: its codex turn ended with no hook; idling it");
        let signal = AgentSignal {
            event: "Interrupt".into(),
            ..Default::default()
        };
        self.apply(terminal_id, &signal);
    }

    pub(crate) fn notify_spawner_asking(&self, terminal_id: &str, tool: Option<ToolKey>) {
        if let Some(rt) = self.runtime.upgrade() {
            super::notices::on_pty_ask(&rt, terminal_id, tool);
        }
    }

    pub(crate) async fn sync_rollout_before_ask(
        self: &Arc<Self>,
        terminal_id: &str,
        signal: &AgentSignal,
    ) {
        if signal.event != "PermissionRequest" {
            return;
        }
        let target = {
            let entries = lock(&self.entries);
            let Some(entry) = entries.get(terminal_id) else {
                return;
            };
            if entry.agent.engine_id != CODEX_ENGINE
                || entry.remote.is_some()
                || !speaks_for(signal, &entry.agent)
            {
                return;
            }
            let Some(path) = signal.transcript_path.as_ref() else {
                return;
            };
            let session = signal_session(signal)
                .or(entry.agent.provider_session_id.as_deref())
                .map(str::to_string);
            (entry.rollout.clone(), PathBuf::from(path), session)
        };
        let (tail, path, session) = target;
        let delta = tokio::task::spawn_blocking(move || {
            let mut tail = lock(&tail);
            tail.read(&path)
        })
        .await;
        let Ok(Ok(mut delta)) = delta else {
            return;
        };
        let mut entries = lock(&self.entries);
        let entry = entries
            .get_mut(terminal_id)
            .filter(|entry| entry.agent.provider_session_id == session);
        if let Some(entry) = entry {
            let before = entry.agent.clone();
            if let Some(reviewer) = delta.approvals_reviewer.take() {
                entry.approvals_reviewer = Some(reviewer);
            }
            delta.apply(&mut entry.agent.status);
            self.publish(entry, terminal_id, &before);
        }
    }

    #[cfg(unix)]
    pub(crate) fn remote_ask(
        self: &Arc<Self>,
        terminal_id: &str,
        tool: Option<&ToolKey>,
        is_question: bool,
    ) -> Option<(u64, bool)> {
        let mut entries = lock(&self.entries);
        let entry = entries.get_mut(terminal_id)?;
        let before = entry.agent.clone();
        if !asking(entry.agent.state) {
            entry.agent.state = match is_question {
                true => PtyAgentState::AwaitingQuestion,
                false => PtyAgentState::AwaitingPermission,
            };
            entry.agent.activity = tool.map(called);
            entry.agent.last_reply_stale = entry.agent.last_reply.is_some();
            self.publish(entry, terminal_id, &before);
            return Some((entry.ask, true));
        }
        Some((entry.ask, false))
    }

    #[cfg(unix)]
    pub(crate) fn approval_resolved(
        self: &Arc<Self>,
        terminal_id: &str,
        ask: u64,
        remaining: bool,
    ) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return;
        };
        if entry.ask != ask || !asking(entry.agent.state) || remaining {
            return;
        }
        let before = entry.agent.clone();
        close_ask(entry);
        self.publish(entry, terminal_id, &before);
    }

    /// codex (0.174) fires no hook before a session's first prompt, at launch or on an embedded
    /// resume, so its composer on screen is the TUI up: `Starting` goes `Idle`. A resume over its
    /// app-server waits for the loaded thread instead (`composer_idles` false), and its TUI draws
    /// the composer before it learns the thread is held. Until either, a thread another process
    /// holds asks the person to retry it. Until its first turn, a dialog codex draws over the
    /// composer (folder trust, hook review, update) is a prompt for the person, as the composer
    /// shows only a moment before it; the composer back is the dialog answered.
    pub(crate) fn watch_codex_tui(self: &Arc<Self>, terminal_id: &str, composer_idles: bool) {
        let Some((screen, remote, input)) = lock(&self.entries)
            .get(terminal_id)
            .map(|e| (e.session.screen(), e.remote.clone(), e.input.clone()))
        else {
            return;
        };
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::spawn(async move {
            let deadline = Instant::now() + COMPOSER_WAIT;
            let mut held_elsewhere = false;
            while let Some(prompting) = agents.before_first_turn(&id) {
                if !prompting && Instant::now() >= deadline {
                    break;
                }
                let rows = screen.rows();
                let elsewhere = rows.as_deref().is_some_and(codex_open_elsewhere);
                if elsewhere != held_elsewhere {
                    held_elsewhere = elsewhere;
                    agents.startup_prompt(&id, elsewhere);
                    // Its wait for the loaded thread may have run out on the retry screen.
                    if let Some(remote) = remote.as_ref().filter(|_| !elsewhere) {
                        remote.subscribe();
                    }
                }
                let composer = rows.as_deref().is_some_and(codex_ready);
                // A picker the app is driving, or the resume's own Esc on the hook review.
                let ours = input.try_lock().is_err();
                let dialog = !ours
                    && rows
                        .as_deref()
                        .is_some_and(|rows| codex_dialog(rows) && !dismissed_by_resume(rows));
                if dialog || composer {
                    agents.startup_prompt(&id, dialog);
                }
                if composer_idles && composer {
                    agents.tui_up(&id);
                }
                tokio::time::sleep(COMPOSER_POLL).await;
            }
        });
    }

    /// claude draws its folder-trust prompt before its `SessionStart` hook, so a launch with no
    /// first prompt read `Starting` under it. Until that first hook, a choice over its input box
    /// is a prompt for the person. A first prompt on its way reads the screen itself and answers
    /// its own worktree's trust, so the watch steps aside while one is owed.
    pub(crate) fn watch_claude_startup(self: &Arc<Self>, terminal_id: &str) {
        let Some((screen, input)) = lock(&self.entries)
            .get(terminal_id)
            .map(|e| (e.session.screen(), e.input.clone()))
        else {
            return;
        };
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::spawn(async move {
            let deadline = Instant::now() + COMPOSER_WAIT;
            while let Some(prompting) = agents.before_first_turn(&id) {
                if !prompting && Instant::now() >= deadline {
                    break;
                }
                let ours = agents.prompt_owed(&id) || input.try_lock().is_err();
                if !ours {
                    let showing = screen
                        .rows()
                        .is_some_and(|rows| covered(&rows) || folder_trust(&rows).is_some());
                    agents.startup_prompt(&id, showing);
                }
                tokio::time::sleep(COMPOSER_POLL).await;
            }
        });
    }

    fn prompt_owed(&self, terminal_id: &str) -> bool {
        lock(&self.entries)
            .get(terminal_id)
            .and_then(|e| e.prompt_owed_until)
            .is_some_and(|until| Instant::now() < until)
    }

    /// Before the agent's first hook, while it comes up or (codex) idles at its composer: whether
    /// a startup prompt shows. `None` once a hook came, it exited, or the entry went.
    fn before_first_turn(&self, terminal_id: &str) -> Option<bool> {
        lock(&self.entries)
            .get(terminal_id)
            .filter(|e| e.signals == 0)
            .filter(|e| {
                e.startup_prompt.is_some()
                    || matches!(e.agent.state, PtyAgentState::Starting | PtyAgentState::Idle)
            })
            .map(|e| e.startup_prompt.is_some())
    }

    /// The composer shows, so no startup prompt is over it any more either.
    fn tui_up(self: &Arc<Self>, terminal_id: &str) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id).filter(|e| {
            e.agent.state == PtyAgentState::Starting
                || (e.startup_prompt.is_some()
                    && e.agent.state == PtyAgentState::AwaitingPermission)
        }) else {
            return;
        };
        let before = entry.agent.clone();
        entry.startup_prompt = None;
        entry.agent.state = PtyAgentState::Idle;
        self.publish(entry, terminal_id, &before);
    }

    /// A prompt before the first turn shows or went. It covers `Starting`, or a codex idle at its
    /// composer before any hook (codex draws its dialogs over the composer it drew first).
    pub(crate) fn startup_prompt(self: &Arc<Self>, terminal_id: &str, showing: bool) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(terminal_id) else {
            return;
        };
        let before = entry.agent.clone();
        let state = entry.agent.state;
        let covers = state == PtyAgentState::Starting
            || (state == PtyAgentState::Idle && entry.signals == 0);
        if showing && covers && entry.startup_prompt.is_none() {
            entry.startup_prompt = Some(state);
            entry.agent.state = PtyAgentState::AwaitingPermission;
        } else if !showing && let Some(under) = entry.startup_prompt.take() {
            unprompt(&mut entry.agent, under);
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
        if let Some(under) = entry.startup_prompt.take() {
            unprompt(&mut entry.agent, under);
        }
        let remote = entry.remote.clone();
        let auto_review_ask = entry.agent.engine_id == CODEX_ENGINE
            && signal.event == "PermissionRequest"
            && match &remote {
                Some(remote) => remote.auto_reviews_approvals(),
                None => {
                    entry.codex_screen.is_some()
                        && entry
                            .approvals_reviewer
                            .as_deref()
                            .is_some_and(is_auto_reviewer)
                }
            };
        let keep_asking = remote
            .as_ref()
            .is_some_and(|r| r.has_open_approval(entry.ask, None))
            || another_deferred_shows(entry, signal);
        fold(entry, signal, auto_review_ask, keep_asking);
        if asking(before.state)
            && asking(entry.agent.state)
            && !raises_ask(signal, auto_review_ask)
            && let Some(arm) = &mut entry.settle
            && arm.signals + 1 == entry.signals
        {
            arm.signals = entry.signals;
        }
        if signal.event == "SessionStart"
            && entry.agent.provider_session_id != before.provider_session_id
        {
            entry.approvals_reviewer = None;
            entry.deferred_asks.clear();
        }
        let mut spawn_deferred_watch = None;
        if auto_review_ask && remote.is_none() {
            let key = (
                signal.tool_name.clone().unwrap_or_default(),
                signal.tool_target.clone(),
            );
            entry.deferred_asks.push(key);
            if !entry.deferred_watch {
                entry.deferred_watch = true;
                spawn_deferred_watch = entry.codex_screen.clone();
            }
        }
        if !mid_turn(entry.agent.state) {
            entry.deferred_asks.clear();
        }
        let finished = (signal.event == "PostToolUse")
            .then(|| signal.tool_name.clone())
            .flatten()
            .map(|tool| Call {
                tool,
                target: signal.tool_target.clone(),
            });
        tracing::debug!(
            "terminal {terminal_id}: {} {} folded {:?} -> {:?}",
            signal.event,
            signal.tool_name.as_deref().unwrap_or("-"),
            before.state,
            entry.agent.state
        );
        let asking_in = asking(entry.agent.state).then_some(entry.ask);
        permission_holds::settle(&mut entry.holds, asking_in, finished.as_ref());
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
            entry.turn_id = signal.turn_id.clone();
            // Once the resumed agent runs a new turn, a re-run task matching a pre-restart screen
            // label is a fresh run; transcript task ids stay retired because they are unique.
            entry.dead_task_ids.retain(|id| !id.starts_with("screen:"));
        }
        fold_actions(&mut entry.agent, &mut entry.run, signal);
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
        if let Some(screen) = spawn_deferred_watch {
            self.watch_codex_deferred_ask(terminal_id, screen);
        }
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
        tail: Arc<Mutex<crate::codex::rollout::RolloutTail>>,
        path: PathBuf,
        session: Option<String>,
    ) {
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::task::spawn_blocking(move || {
            let mut tail = lock(&tail);
            let mut delta = match tail.read(&path) {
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
                if let Some(reviewer) = delta.approvals_reviewer.take() {
                    entry.approvals_reviewer = Some(reviewer);
                }
                delta.apply(&mut entry.agent.status);
                agents.publish(entry, &id, &before);
            }
        });
    }

    fn watch_codex_deferred_ask(self: &Arc<Self>, terminal_id: &str, screen: Arc<Screen>) {
        let agents = self.clone();
        let id = terminal_id.to_string();
        tokio::spawn(async move {
            loop {
                let state = {
                    let mut entries = lock(&agents.entries);
                    match entries.get_mut(&id) {
                        Some(entry)
                            if !entry.deferred_asks.is_empty() && mid_turn(entry.agent.state) =>
                        {
                            Some(asking(entry.agent.state))
                        }
                        Some(entry) => {
                            entry.deferred_watch = false;
                            None
                        }
                        None => None,
                    }
                };
                let Some(already_asking) = state else {
                    return;
                };
                if !already_asking && screen.rows().as_deref().is_some_and(codex_dialog) {
                    agents.promote_deferred_ask(&id);
                }
                tokio::time::sleep(DEFERRED_ASK_POLL).await;
            }
        });
    }

    fn promote_deferred_ask(self: &Arc<Self>, terminal_id: &str) {
        let promoted = {
            let mut entries = lock(&self.entries);
            let Some(entry) = entries.get_mut(terminal_id) else {
                return;
            };
            if entry.deferred_asks.is_empty()
                || asking(entry.agent.state)
                || !mid_turn(entry.agent.state)
            {
                return;
            }
            let before = entry.agent.clone();
            let tool = entry
                .deferred_asks
                .last()
                .filter(|(name, _)| !name.is_empty())
                .cloned();
            entry.agent.state = PtyAgentState::AwaitingPermission;
            entry.agent.activity = tool.as_ref().map(called);
            entry.agent.last_reply_stale = entry.agent.last_reply.is_some();
            self.publish(entry, terminal_id, &before);
            Some(tool)
        };
        if let Some(tool) = promoted {
            self.notify_spawner_asking(terminal_id, tool);
        }
    }

    /// Off the async runtime: reads newly appended Claude transcript lines for background tasks
    /// and the task list. What it reads belongs to `session`, and lands only while the agent is in it.
    fn read_claude_tasks(
        self: &Arc<Self>,
        terminal_id: &str,
        tail: Arc<Mutex<crate::claude::task_log::ClaudeTaskTail>>,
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
            self.notify_asking(entry);
        }
        // WHY: a count alone waits for the next change, so counting adds no events.
        let counted_only = PtyAgent {
            actions: before.actions.clone(),
            ..entry.agent.clone()
        } == *before;
        if counted_only {
            return;
        }
        let quiet_only = PtyAgent {
            activity: before.activity.clone(),
            actions: before.actions.clone(),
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
            if !entry.agent.hooked
                || entry.agent.engine_id == ANTIGRAVITY_ENGINE
                || read_screen(entry).is_none()
                || !settles(entry.agent.state, true)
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
                    entry.deferred_asks.clear();
                    self.emit(entry);
                }
                // WHY: a loaded agent can repaint later than SETTLE_QUIET after an Esc, and no hook follows.
                Err(_) if !stale && arm.at.elapsed() < SETTLE_GIVE_UP => continue,
                _ => {}
            }
            entry.settle = None;
            return;
        }
    }

    fn notify_asking(
        &self,
        Entry {
            agent,
            session,
            ask,
            ..
        }: &Entry,
    ) {
        let asked = agent.activity.as_deref().unwrap_or_default();
        let question = (asked.strip_prefix("AskUserQuestion").map(str::trim))
            .or((agent.state == PtyAgentState::AwaitingQuestion).then_some(""));
        let (need, body, tool) = match (question, asked) {
            (Some(""), _) => ("has a question", "The question is in its terminal.", None),
            (Some(text), _) => ("has a question", text, None),
            (None, "") => ("needs permission", "The request is in its terminal.", None),
            (None, call) => ("needs permission", call, call.split_whitespace().next()),
        };
        let name = agent.title.as_ref().unwrap_or(&agent.engine_id);
        let _ = self.events.send(RuntimeEvent::UiRequested {
            request: UiRequest::Notify {
                workstream_id: agent.workstream_id.clone(),
                title: format!("{name} {need}"),
                body: body.into(),
                session_id: None,
                terminal_id: Some(agent.terminal_id.clone()),
                from_lead: false,
                about: None,
                asking: Some(Asking {
                    driver: session.driver().filter(|_| agent.spawned_by.is_none()),
                    tool: tool.map(str::to_string),
                    request: Some(ask.to_string()),
                }),
            },
        });
    }

    fn emit(&self, entry: &mut Entry) {
        if mid_turn(entry.agent.state) {
            entry.last_turn_at = entry
                .agent
                .turn_started_at
                .or(entry.last_turn_at)
                .or_else(|| Some(now_ms()));
        } else {
            if entry.agent.turn_started_at.is_some() {
                entry.last_turn_at = Some(now_ms());
            }
            entry.agent.turn_started_at = None;
        }
        permission_holds::settle(
            &mut entry.holds,
            asking(entry.agent.state).then_some(entry.ask),
            None,
        );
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
    Exited(String),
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
                        (StoreOp::Exited(id), Some(db)) => {
                            let written = db.mark_pty_agent_exited(&id);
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

/// The ask on screen was answered: a startup prompt goes back to what it covered, `Starting` for
/// `SessionStart` to idle, and any other leaves the turn running.
fn close_ask(entry: &mut Entry) {
    if let Some(under) = entry.startup_prompt.take() {
        unprompt(&mut entry.agent, under);
    } else {
        entry.asks.clear();
        entry.agent.state = PtyAgentState::Working;
    }
}

/// A settle may have idled it since.
fn unprompt(agent: &mut PtyAgent, under: PtyAgentState) {
    if agent.state == PtyAgentState::AwaitingPermission {
        agent.state = under;
    }
}

/// The hook review a resume over the app-server dismisses itself (`skip_hook_review`).
#[cfg(unix)]
fn dismissed_by_resume(rows: &[String]) -> bool {
    super::codex_remote::hook_review(rows)
}

#[cfg(not(unix))]
fn dismissed_by_resume(_rows: &[String]) -> bool {
    false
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

// WHY: codex draws a dialog only once its hook returns, so the composer after one isn't an answer.
fn raises_ask(signal: &AgentSignal, auto_review_ask: bool) -> bool {
    match signal.event.as_str() {
        "PermissionRequest" => !auto_review_ask,
        "PreToolUse" => signal.tool_name.as_deref() == Some("AskUserQuestion"),
        _ => false,
    }
}

fn tool_key(signal: &AgentSignal) -> Option<ToolKey> {
    signal
        .tool_name
        .clone()
        .map(|name| (name, signal.tool_target.clone()))
}

fn another_deferred_shows(entry: &Entry, signal: &AgentSignal) -> bool {
    let ends_one = tool_key(signal).is_some_and(|key| entry.deferred_asks.contains(&key));
    entry.deferred_asks.len() > usize::from(ends_one)
        && entry
            .codex_screen
            .as_ref()
            .and_then(|screen| screen.rows())
            .is_some_and(|rows| codex_dialog(&rows))
}

fn end_ask(asks: &mut Vec<ToolKey>, key: &ToolKey) -> bool {
    asks.iter()
        .position(|ask| ask == key)
        .map(|at| asks.remove(at))
        .is_some()
}

fn fold(entry: &mut Entry, signal: &AgentSignal, auto_review_ask: bool, keep_asking: bool) {
    let Entry {
        agent,
        asks,
        deferred_asks,
        session_id_captured,
        pending_tasks,
        dead_task_ids,
        finished_task_ids,
        ..
    } = entry;
    let was_asking = asking(agent.state);
    let tool = || tool_key(signal);
    let ended_ask = signal.event == "PostToolUse"
        && tool().is_some_and(|key| end_ask(asks, &key) || end_ask(deferred_asks, &key));
    let tool_activity = || {
        let target = signal.tool_target.clone().or(signal.question.clone());
        (signal.tool_name.clone()).map(|name| called(&(name, target)))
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
            agent.activity = tool_activity();
            agent.last_reply_stale = agent.last_reply.is_some();
            asks.extend(tool());
        }
        // A parallel or subagent tool's hooks don't answer the ask on screen; its own result does.
        "PreToolUse" if was_asking => {}
        "PostToolUse" if was_asking => {
            if ended_ask && asks.is_empty() && !keep_asking {
                agent.state = PtyAgentState::Working;
                agent.activity = tool_activity();
            }
        }
        "PreToolUse" | "PostToolUse" => {
            agent.state = PtyAgentState::Working;
            agent.activity = tool_activity();
            agent.last_reply_stale = agent.last_reply.is_some();
        }
        "PermissionRequest" if auto_review_ask => {
            if !was_asking {
                agent.state = PtyAgentState::Working;
                agent.last_reply_stale = agent.last_reply.is_some();
            }
        }
        "PermissionRequest" => {
            agent.state = PtyAgentState::AwaitingPermission;
            agent.activity = tool_activity();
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
    if let Some(task) = &signal.task_started
        && !dead_task_ids.contains(&task.id)
        && !finished_task_ids.contains(&task.id)
        && !pending_tasks.iter().any(|existing| existing.id == task.id)
    {
        pending_tasks.push(task.clone());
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

// WHY: no hook reports the reply's text, so a run goes on until an edit, a skill, a subagent, a
// question or the turn's end.
fn fold_actions(agent: &mut PtyAgent, run: &mut ActionRun, signal: &AgentSignal) {
    match (signal.event.as_str(), &signal.action) {
        ("UserPromptSubmit" | "SessionStart", _) => run.clear(),
        ("PreToolUse", Some(action)) if action.kind == ActionKind::Agent => {
            run.batch(action.clone())
        }
        ("PreToolUse", Some(action)) => run.call(action.clone()),
        ("PreToolUse", None) if signal.tool_name.as_deref() == Some("AskUserQuestion") => run.end(),
        _ => {}
    }
    let calling = matches!(signal.event.as_str(), "PreToolUse" | "PostToolUse")
        && agent.state == PtyAgentState::Working;
    if calling {
        agent.actions = Some(run.counts());
    }
    if agent.activity.is_none() || matches!(signal.event.as_str(), "StopFailure" | "SessionEnd") {
        agent.actions = None;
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

/// Ends the app-servers a crashed server left, by their pid files, and waits for them to exit
/// (each holds its thread's writer lock until then, which the restore resumes), then drops their
/// sockets.
fn prune_app_servers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    let has = |path: &Path, ext: &str| path.extension().is_some_and(|e| e == ext);
    let reaped: Vec<u32> = paths
        .iter()
        .filter(|p| has(p, "pid"))
        .filter_map(|pid_file| crate::process::orphan::reap_now(pid_file))
        .collect();
    let deadline = Instant::now() + REAPED_EXIT_WAIT;
    // A zombie's command line reads empty: it has exited, and its locks went with it.
    let running = |pid: &u32| crate::process::orphan::cmdline(*pid).is_some_and(|c| !c.is_empty());
    while reaped.iter().any(running) {
        if Instant::now() >= deadline {
            tracing::warn!(
                "a reaped codex app-server was still running after {REAPED_EXIT_WAIT:?}"
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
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
        let cut = text.floor_char_boundary(max_bytes);
        return text[..cut].to_string();
    };
    let limit = text.floor_char_boundary(budget);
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
