pub mod account;
pub mod agent_control;
pub mod agents;
mod archive_on_merge;
pub mod attachments;
mod attribution;
pub mod avatars;
pub mod cli_auto_update;
mod doc_status;
pub mod goals;
pub mod image_format;
pub mod image_paths;
pub mod image_scale;
pub(crate) mod lead_dirs;
pub mod library;
pub mod merge_line;
pub mod migrations;
mod notes;
mod operation_locks;
pub mod ports;
pub mod pr_watcher;
mod profile_lock;
pub mod projects;
pub mod prompts;
pub mod providers;
pub mod release_notes;
pub mod reviews;
pub mod script_registry;
pub mod scripts;
pub mod session_images;
pub mod sessions;
pub mod settings_service;
pub mod setup;
pub mod shutdown;
pub mod skills;
pub mod terminal_registry;
pub mod terminals;
mod tool_images;
pub mod watch;
pub mod workstreams;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast};

use hyprlayer_models::runtime::ThoughtsIndexUpdateKind;
use hyprlayer_models::{HostStats, RuntimeEvent};

use crate::host_stats::HostSampler;

pub use crate::env::{RuntimeEnvironment, RuntimePaths};

use crate::account::endpoints::CloudEndpoints;
use crate::config::ConfigService;
use crate::error::Result;
use crate::index::ThoughtsIndex;
use crate::index::respell;
use crate::index::watcher::WatchHandle;
use crate::opencode::runtime::OpenCodeManager;
use crate::process::binaries::{
    BinaryFingerprint, BinaryKind, BinaryResolver, BinaryState, BinaryStatus, MachinePath,
};
use crate::settings::SettingsStore;
use crate::store::Db;
use crate::worktree::WorktreeManager;

use agent_control::links::AgentLinks;
use agent_control::pty_agents::PtyAgents;
use agent_control::{AgentControlEndpoint, AgentHops, AgentTokens, SpawnLocks};
use attribution::DocAttribution;
use operation_locks::{SkillLocks, WorkstreamLocks};
use ports::{CliConfigCli, ConfigCli, LifecycleRunner, ProviderHttp, ReqwestProviderHttp};
use pr_watcher::{PrBudget, PrCache, PrKick, PrWatcherContext, WorktreeWatch};
use profile_lock::ProfileLock;
use script_registry::ScriptRegistry;
use sessions::SessionActors;
use sessions::registry::SessionRegistry;
use shutdown::{ShutdownCoordinator, ShutdownReport, TrackedTask};
use terminal_registry::TerminalRegistry;

const EVENT_CAP: usize = 256;
const CONFIG_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MISSING_BINARY_POLL: Duration = Duration::from_secs(3);
const BACKGROUND_FETCH: Duration = Duration::from_secs(5 * 60);
const ARCHIVE_SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
const PROVIDER_HTTP_TIMEOUT: Duration = Duration::from_secs(28);
const ORPHAN_EXIT_WAIT: Duration = Duration::from_secs(2);
const ORPHAN_POLL: Duration = Duration::from_millis(50);

pub struct RuntimeOptions {
    pub environment: RuntimeEnvironment,
    pub paths: RuntimePaths,
    pub agent_control: Option<AgentControlEndpoint>,
    pub machine_path: Option<MachinePath>,
}

impl RuntimeOptions {
    pub fn new(environment: RuntimeEnvironment, paths: RuntimePaths) -> Self {
        Self {
            environment,
            paths,
            agent_control: None,
            machine_path: None,
        }
    }

    /// Without an endpoint no spawn carries agent identity.
    pub fn with_agent_control(mut self, endpoint: AgentControlEndpoint) -> Self {
        self.agent_control = Some(endpoint);
        self
    }

    pub fn with_machine_path(mut self, read: MachinePath) -> Self {
        self.machine_path = Some(read);
        self
    }
}

struct Watchers {
    index_watch: AsyncMutex<Option<WatchHandle>>,
    worktree_watch: WorktreeWatch,
    pr_cache: PrCache,
    pr_kick: Arc<PrKick>,
    pr_budget: Arc<PrBudget>,
    archive_wake: Arc<Notify>,
    notes: Arc<notes::NotesWatch>,
}

pub struct HyprlayerRuntime {
    /// For tasks that outlive a call; a `Weak`, so they never hold the profile lock.
    handle: Weak<HyprlayerRuntime>,
    environment: RuntimeEnvironment,
    paths: RuntimePaths,
    avatars: avatars::AvatarCache,
    config: Arc<ConfigService>,
    binaries: Arc<BinaryResolver>,
    settings: Arc<SettingsStore>,
    db: Arc<Db>,
    worktrees: Arc<WorktreeManager>,
    index: Arc<ThoughtsIndex>,
    session_registry: Arc<SessionRegistry>,
    session_actors: Arc<SessionActors>,
    goal_runners: Arc<goals::GoalRunners>,
    merge_runners: Arc<merge_line::runner::MergeRunners>,
    pub(crate) archive_runners: Arc<archive_on_merge::ArchiveRunners>,
    attribution: Arc<DocAttribution>,
    session_titler: Arc<sessions::titles::SessionTitler>,
    lead_summaries: Arc<sessions::lead_summary::LeadSummaries>,
    terminals: Arc<TerminalRegistry>,
    lead_codex_sign_in: Arc<sessions::lead_codex_home::LeadCodexSignInGate>,
    scripts: Arc<ScriptRegistry>,
    opencode: Arc<OpenCodeManager>,
    watchers: Watchers,
    focused: Arc<AtomicBool>,
    /// The last full scan's document count, so a rescan that changes nothing
    /// logs at debug.
    indexed_docs: AtomicU32,
    index_stale: AtomicBool,
    focus_changed: Arc<Notify>,
    events: broadcast::Sender<RuntimeEvent>,
    /// Set by the first client's environment overlay; the goal resumer waits on it.
    overlay_arrived: tokio::sync::watch::Sender<bool>,
    config_cli: Arc<dyn ConfigCli>,
    provider_http: Arc<dyn ProviderHttp + Send + Sync>,
    lifecycle_runner: Option<Arc<dyn LifecycleRunner + Send + Sync>>,
    workstream_locks: WorkstreamLocks,
    skill_locks: SkillLocks,
    cli_auto_update: cli_auto_update::CliAutoUpdateSlot,
    project_add_cancels: projects::ProjectAddCancels,
    account_state: account::AccountState,
    agent_control_endpoint: Option<AgentControlEndpoint>,
    agent_tokens: AgentTokens,
    agent_hops: AgentHops,
    agent_spawn_locks: SpawnLocks,
    lead_post: agent_control::lead_post::LeadPost,
    lead_clearance: Arc<tokio::sync::RwLock<()>>,
    claimed_seats: agent_control::leads::ClaimedSeats,
    agent_links: Arc<AgentLinks>,
    pty_agents: Arc<PtyAgents>,
    wakes: agent_control::wake::Wakes,
    child_notices: Arc<agent_control::notices::ChildNotices>,
    coordinator: ShutdownCoordinator,
    tasks: AsyncMutex<Vec<TrackedTask>>,
    notice_worker: AsyncMutex<Option<TrackedTask>>,
    /// Sessions whose harness the last server run left running; only their next relaunch is announced.
    cut_off: std::sync::Mutex<HashSet<String>>,
    remote_control_urls: std::sync::Mutex<HashMap<String, String>>,
    /// `None` where sysinfo cannot read this OS.
    host: Option<Arc<HostSampler>>,
    profile_lock: std::sync::Mutex<Option<ProfileLock>>,
}

impl HyprlayerRuntime {
    pub async fn open(options: RuntimeOptions) -> Result<Arc<Self>> {
        Self::open_with(options, None, None).await
    }

    pub(crate) async fn open_with(
        options: RuntimeOptions,
        config_cli: Option<Arc<dyn ConfigCli>>,
        lifecycle_runner: Option<Arc<dyn LifecycleRunner + Send + Sync>>,
    ) -> Result<Arc<Self>> {
        let RuntimeOptions {
            environment,
            paths,
            agent_control,
            machine_path,
        } = options;

        let profile_lock = ProfileLock::acquire(&paths.app_data_dir)?;
        crate::process::repo_holds(paths.app_data_dir.join(".runs"));
        crate::process::record_runs(&paths.app_data_dir).await;

        migrations::apply_pending(&paths)?;

        let config = Arc::new(ConfigService::new(
            paths.hyprlayer_config_file.clone(),
            environment.home_dir.clone(),
        ));
        let settings = Arc::new(SettingsStore::load(paths.app_config_dir.clone()));
        let loaded_settings = settings.get().await;
        let mut binary_overrides: std::collections::HashMap<_, _> = loaded_settings
            .binary_overrides
            .iter()
            .map(|(k, v)| (*k, std::path::PathBuf::from(v)))
            .collect();
        if let Some(path) = loaded_settings
            .providers
            .antigravity
            .binary_path
            .as_deref()
            .filter(|p| !p.is_empty())
        {
            binary_overrides.insert(
                crate::process::binaries::BinaryKind::Antigravity,
                std::path::PathBuf::from(path),
            );
        }
        let binaries = Arc::new(
            BinaryResolver::initialize(&environment, binary_overrides, machine_path)
                .with_cli_config_lock(paths.app_data_dir.join("cli-config.lock")),
        );
        crate::process::orphan::reap(
            &paths
                .app_data_dir
                .join(crate::opencode::runtime::OPENCODE_PID_FILE),
        );

        let db_path = paths.app_data_dir.join("hyprlayer.db");
        let db = Arc::new(Db::open(&db_path)?);
        lead_dirs::prune(&paths.app_data_dir, &db);

        let mut cut_off = HashSet::new();
        if let Ok(queued) = db.pending_wakes() {
            if !queued.is_empty() {
                tracing::info!(
                    "{} wake(s) an earlier start never ran are still queued",
                    queued.len()
                );
            }
            cut_off.extend(queued.into_iter().map(|(session, _)| session));
        }
        if let Ok(orphans) = db.list_orphans() {
            cut_off.extend(orphans.iter().map(|(_, session, _)| session.clone()));
            if !orphans.is_empty() {
                let Reaped { reaped, running } = reap_orphans(&db, &orphans).await;
                // A pid may since belong to something else; the program says.
                let described: Vec<String> = orphans
                    .iter()
                    .filter(|(pid, ..)| !reaped.contains(pid))
                    .filter_map(|(pid, session, _)| {
                        let program = crate::process::orphan::running_program(*pid as u32)?;
                        Some(format!("{pid} (session {session}) still runs {program}"))
                    })
                    .collect();
                if !described.is_empty() {
                    tracing::warn!(
                        "{} agent process(es) outlived a previous run: {}",
                        described.len(),
                        described.join("; ")
                    );
                }
                if let Err(e) = db.queue_orphan_wakes(&running) {
                    tracing::warn!(
                        "could not queue wakes for the sessions a previous run cut off: {e}"
                    );
                }
            }
        }

        match sessions::forwarder::finish_rewinds(&db) {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} rewind(s) a previous run was cut off in are finished"),
            Err(e) => tracing::warn!("could not finish a previous run's rewinds: {e}"),
        }
        match db.fail_unlaunched_sessions(
            "The server stopped before the agent reported that it had started.",
        ) {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} session(s) a previous run never launched are now failed"),
            Err(e) => {
                tracing::warn!("could not record sessions a previous run never launched: {e}")
            }
        }
        match db.settle_partial_replies() {
            Ok(0) => {}
            Ok(n) => {
                tracing::info!("{n} reply(s) a previous run cut off are kept as far as they got")
            }
            Err(e) => tracing::warn!("could not keep the replies a previous run cut off: {e}"),
        }
        // WHY: claude outlives a killed server, and reads what it was given with nobody to say so.
        match sessions::held::settle_read(
            &db,
            &paths.claude_config_dir,
            loaded_settings.agent_control.lead().enabled,
        ) {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} message(s) were read after a previous run was cut off"),
            Err(e) => tracing::warn!("could not check what a previous run's agents read: {e}"),
        }
        // Nothing is live before this runtime spawns it, so no row may claim to be.
        match db.settle_stale_sessions() {
            Ok(0) => {}
            Ok(n) => tracing::info!("{n} session(s) a previous run left mid-turn are now idle"),
            Err(e) => tracing::warn!("could not settle sessions a previous run left mid-turn: {e}"),
        }
        if let Err(e) = db.drop_outdated_contexts() {
            tracing::warn!("could not drop the contexts their chats have moved past: {e}");
        }

        let settings_snapshot = settings.get().await;
        let worktree_root = crate::storage_path::worktree_root(
            settings_snapshot.worktree_root.as_deref(),
            &environment.home_dir,
            &paths.default_worktree_root,
        );

        tracing::info!(
            "runtime opened: data {}, worktrees {}, config {}",
            paths.app_data_dir.display(),
            worktree_root.display(),
            paths.hyprlayer_config_file.display()
        );

        let (events, _) = broadcast::channel(EVENT_CAP);
        settings.announce_to(events.clone());
        binaries.announce_to(events.clone());
        let attribution = Arc::new(DocAttribution::new(
            db.clone(),
            config.clone(),
            events.clone(),
        ));
        let session_actors = Arc::new(SessionActors::new(
            db.clone(),
            events.clone(),
            Some(attribution.clone()),
        ));

        let config_cli =
            config_cli.unwrap_or_else(|| Arc::new(CliConfigCli::new(binaries.clone())));
        let provider_http: Arc<dyn ProviderHttp + Send + Sync> = Arc::new(
            ReqwestProviderHttp::new(PROVIDER_HTTP_TIMEOUT, &environment),
        );
        let cloud = CloudEndpoints::resolve(&environment);
        tracing::info!(
            "Cloud account: {} pool, sign-in at {}",
            cloud.pool.as_str(),
            cloud.login_url
        );
        let worktrees = Arc::new(
            WorktreeManager::new(worktree_root)
                .with_env_overlay(environment.env_overlay.clone())
                .with_binaries(binaries.clone()),
        );

        let terminals = Arc::new(TerminalRegistry::new());
        let agent_links = Arc::new(AgentLinks::default());
        agent_control::resume::restore_links(&db, &agent_links);

        Ok(Arc::new_cyclic(|handle| {
            let pty_agents = Arc::new(PtyAgents::new(
                &paths.app_data_dir,
                agent_control
                    .as_ref()
                    .and_then(|endpoint| endpoint.runtime_dir.as_deref()),
                events.clone(),
                terminals.clone(),
                agent_links.clone(),
                db.clone(),
                handle.clone(),
            ));
            Self {
                handle: handle.clone(),
                config_cli,
                provider_http,
                lifecycle_runner,
                avatars: avatars::AvatarCache::default(),
                workstream_locks: WorkstreamLocks::new(),
                skill_locks: SkillLocks::default(),
                cli_auto_update: cli_auto_update::CliAutoUpdateSlot::default(),
                project_add_cancels: projects::ProjectAddCancels::default(),
                account_state: account::AccountState::new(cloud, &paths.app_config_dir),
                agent_control_endpoint: agent_control,
                agent_tokens: AgentTokens::default(),
                agent_hops: AgentHops::default(),
                agent_spawn_locks: SpawnLocks::default(),
                lead_post: agent_control::lead_post::LeadPost::default(),
                lead_clearance: Arc::default(),
                claimed_seats: agent_control::leads::ClaimedSeats::default(),
                agent_links,
                pty_agents,
                wakes: agent_control::wake::Wakes::default(),
                child_notices: Arc::default(),
                config,
                binaries,
                settings,
                db,
                worktrees,
                index: Arc::new(ThoughtsIndex::new()),
                session_registry: Arc::new(SessionRegistry::new()),
                session_actors,
                goal_runners: Arc::default(),
                merge_runners: Arc::default(),
                archive_runners: Arc::default(),
                attribution,
                session_titler: Arc::default(),
                lead_summaries: Arc::default(),
                terminals,
                lead_codex_sign_in: Arc::default(),
                scripts: Arc::new(ScriptRegistry::new()),
                opencode: Arc::new(OpenCodeManager::new()),
                watchers: Watchers {
                    index_watch: AsyncMutex::new(None),
                    worktree_watch: Arc::default(),
                    pr_cache: Arc::default(),
                    pr_kick: Arc::default(),
                    pr_budget: Arc::default(),
                    archive_wake: Arc::new(Notify::new()),
                    notes: Arc::default(),
                },
                focused: Arc::new(AtomicBool::new(true)),
                indexed_docs: AtomicU32::new(u32::MAX),
                index_stale: AtomicBool::new(false),
                focus_changed: Arc::new(Notify::new()),
                events,
                overlay_arrived: tokio::sync::watch::Sender::new(false),
                environment,
                paths,
                coordinator: ShutdownCoordinator::new(),
                tasks: AsyncMutex::new(Vec::new()),
                notice_worker: AsyncMutex::new(None),
                cut_off: std::sync::Mutex::new(cut_off),
                host: HostSampler::new().ok().map(Arc::new),
                remote_control_urls: std::sync::Mutex::default(),
                profile_lock: std::sync::Mutex::new(Some(profile_lock)),
            }
        }))
    }

    pub(crate) fn remote_control_url(&self, session_id: &str) -> Option<String> {
        self.remote_control_urls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }

    fn set_remote_control_url(&self, session_id: &str, url: Option<String>) {
        let mut urls = self
            .remote_control_urls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match url {
            Some(url) => urls.insert(session_id.to_string(), url),
            None => urls.remove(session_id),
        };
    }

    pub(crate) fn take_cut_off(&self, session_id: &str) -> bool {
        self.cut_off
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id)
    }

    pub async fn start(self: &Arc<Self>) -> Result<()> {
        self.coordinator.try_start()?;
        self.goal_runners.bind(Arc::downgrade(self));

        // Tracked, and holding a `Weak` rather than an `Arc`, because the login-shell
        // probe below carries an eight-second timeout. An untracked task holding a
        // strong reference kept the whole runtime — and so the profile lock — alive
        // for that long after the caller had dropped it, which breaks the contract
        // that dropping a runtime frees its profile for the next one.
        let startup_binaries = self.binaries.clone();
        let startup_events = self.events.clone();
        let startup = Arc::downgrade(self);
        let startup_task = TrackedTask::spawn(async move |stop| {
            let work = async move {
                if startup_binaries.refresh_path().await {
                    let _ = startup_events.send(RuntimeEvent::BinariesChanged);
                }
                log_binaries(&startup_binaries).await;
                let Some(runtime) = startup.upgrade() else {
                    return;
                };
                if runtime.migrate_config_if_needed().await {
                    let _ = startup_events.send(RuntimeEvent::ConfigChanged);
                }
                runtime.rebuild_thoughts_index().await;
                // After the rebuild: tool paths resolve against the loaded roots.
                runtime.attribution.backfill().await;
            };
            tokio::select! {
                _ = work => {}
                _ = stop.notified() => {}
            }
        });

        let config_poll = self.clone();
        let config_task = TrackedTask::spawn(async move |stop| {
            let path = config_poll.config.path().to_path_buf();
            let key = |p: &Path| {
                std::fs::metadata(p)
                    .ok()
                    .map(|m| (m.modified().ok(), m.len()))
            };
            let mut last = key(&path);
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(CONFIG_POLL_INTERVAL) => {}
                    _ = stop.notified() => return,
                }
                let current = key(&path);
                let changed = current != last;
                if changed {
                    last = current;
                    tracing::info!("{} changed; reloading it", path.display());
                    config_poll.config.invalidate().await;
                    let _ = config_poll.events.send(RuntimeEvent::ConfigChanged);
                    config_poll.notes_due();
                }
                if changed || config_poll.index_stale.load(Ordering::Relaxed) {
                    config_poll.rebuild_thoughts_index().await;
                }
            }
        });

        let pr_watcher_task = pr_watcher::spawn(PrWatcherContext {
            runtime: Arc::downgrade(self),
            binaries: self.binaries.clone(),
            db: self.db.clone(),
            config: self.config.clone(),
            worktree_watch: self.watchers.worktree_watch.clone(),
            focused: self.focused.clone(),
            focus_changed: self.focus_changed.clone(),
            events: self.events.clone(),
            env_overlay: self.environment.env_overlay.clone(),
            pr_cache: self.watchers.pr_cache.clone(),
            kick: self.watchers.pr_kick.clone(),
            budget: self.watchers.pr_budget.clone(),
            archive_wake: self.watchers.archive_wake.clone(),
        });

        // A `Weak` for the same reason as startup; a stop mid-sweep drops it
        // between steps, and the next sweep finishes whatever was left.
        let sweeper = Arc::downgrade(self);
        let sweep_task = TrackedTask::spawn(async move |stop| {
            loop {
                {
                    let Some(runtime) = sweeper.upgrade() else {
                        return;
                    };
                    let workstreams = runtime.workstreams();
                    tokio::select! {
                        swept = workstreams.sweep_expired_archives() => {
                            if let Err(e) = swept {
                                tracing::warn!("archive sweep failed: {e}");
                            }
                        }
                        _ = stop.notified() => return,
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(ARCHIVE_SWEEP_INTERVAL) => {}
                    _ = stop.notified() => return,
                }
            }
        });

        // A `Weak` like startup; a stored session is checked off the open path, then on a timer.
        let account_check = Arc::downgrade(self);
        let account_task = TrackedTask::spawn(async move |stop| {
            loop {
                let Some(runtime) = account_check.upgrade() else {
                    return;
                };
                let account = runtime.account();
                tokio::select! {
                    _ = account.check() => {}
                    _ = stop.notified() => return,
                }
                drop(runtime);
                tokio::select! {
                    _ = tokio::time::sleep(account::CHECK_INTERVAL) => {}
                    _ = stop.notified() => return,
                }
            }
        });

        let title_task =
            sessions::titles::spawn_worker(self.session_titler.clone(), Arc::downgrade(self));
        let lead_summary_task =
            sessions::lead_summary::spawn_worker(self.lead_summaries.clone(), self);

        let notice_task = agent_control::notices::spawn_worker(self.child_notices.clone(), self);

        let lead_post_task = agent_control::lead_post::spawn_worker(self);

        let merge_line_task = merge_line::runner::spawn_worker(self);

        let restart_task =
            sessions::wake::spawn_after_restart(self.goal_runners.clone(), Arc::downgrade(self));

        // A required tool is usually installed from a terminal, outside the
        // app. Coming back to the window re-reads the login shell's `PATH`;
        // some Linux compositors never report focus, so a missing tool's
        // likely locations are also checked on a timer, spawning nothing.
        let rescanner = Arc::downgrade(self);
        let focused = self.focused.clone();
        let focus_changed = self.focus_changed.clone();
        let rescan_task = TrackedTask::spawn(async move |stop| {
            let mut was_focused = focused.load(Ordering::Relaxed);
            let mut seen = HashMap::new();
            loop {
                let changed = focus_changed.notified();
                tokio::pin!(changed);
                // Registered before the read: `notify_waiters` keeps no permit.
                changed.as_mut().enable();
                let now = focused.load(Ordering::Relaxed);
                let regained = now && !was_focused;
                was_focused = now;
                {
                    let Some(runtime) = rescanner.upgrade() else {
                        return;
                    };
                    let appeared = runtime.missing_binary_appeared(&mut seen).await;
                    if appeared != Appeared::Nothing || regained {
                        tokio::select! {
                            _ = runtime.rescan_missing_binaries(appeared == Appeared::Found, &mut seen) => {}
                            _ = stop.notified() => return,
                        }
                    }
                }
                tokio::select! {
                    _ = changed => {}
                    _ = tokio::time::sleep(MISSING_BINARY_POLL) => {}
                    _ = stop.notified() => return,
                }
            }
        });

        let fetcher = Arc::downgrade(self);
        let focused = self.focused.clone();
        let focus_changed = self.focus_changed.clone();
        let fetch_task = TrackedTask::spawn(async move |stop| {
            let mut was_focused = focused.load(Ordering::Relaxed);
            let mut last_fetch = Instant::now();
            let mut history = workstreams::FetchHistory::default();
            loop {
                let changed = focus_changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let now = focused.load(Ordering::Relaxed);
                let regained = now && !was_focused;
                was_focused = now;
                if now && (regained || last_fetch.elapsed() >= BACKGROUND_FETCH) {
                    let Some(runtime) = fetcher.upgrade() else {
                        return;
                    };
                    let workstreams = runtime.workstreams();
                    tokio::select! {
                        _ = workstreams.fetch_active_remotes(&mut history, regained) => runtime.notes_due(),
                        _ = stop.notified() => return,
                    }
                    last_fetch = Instant::now();
                }
                tokio::select! {
                    _ = changed => {}
                    _ = tokio::time::sleep(BACKGROUND_FETCH) => {}
                    _ = stop.notified() => return,
                }
            }
        });

        let notes_task = notes::spawn_worker(self);

        let host = self.host.clone();
        let host_task = TrackedTask::spawn(async move |stop| {
            let Some(host) = host else { return };
            loop {
                // Registered before the tick: `notify_waiters` keeps no permit for a late listener.
                let stopped = stop.notified();
                tokio::pin!(stopped);
                stopped.as_mut().enable();
                let sampler = host.clone();
                let _ = tokio::task::spawn_blocking(move || sampler.tick()).await;
                tokio::select! {
                    _ = tokio::time::sleep(crate::host_stats::SAMPLE_EVERY) => {}
                    _ = stopped => return,
                }
            }
        });

        *self.notice_worker.lock().await = Some(notice_task);
        self.tasks.lock().await.extend([
            startup_task,
            host_task,
            config_task,
            pr_watcher_task,
            sweep_task,
            account_task,
            title_task,
            lead_summary_task,
            lead_post_task,
            merge_line_task,
            restart_task,
            rescan_task,
            fetch_task,
            notes_task,
        ]);

        Ok(())
    }

    /// `None` where sysinfo cannot read this OS, or the read panicked.
    pub async fn host_stats(&self) -> Option<HostStats> {
        let host = self.host.clone()?;
        tokio::task::spawn_blocking(move || host.stats()).await.ok()
    }

    pub fn set_foreground(&self, foreground: bool) {
        self.focused.store(foreground, Ordering::Relaxed);
        self.focus_changed.notify_waiters();
    }

    /// Merges a client's overlay (`SSH_AUTH_SOCK` and friends) over every child spawn, per key (ADR-0009).
    pub fn set_env_overlay(&self, mut overlay: std::collections::BTreeMap<String, String>) {
        if overlay
            .get("SSH_AUTH_SOCK")
            .is_some_and(|sock| !is_agent_socket(std::path::Path::new(sock)))
        {
            // A client-side path (a remote laptop's agent) would replace one that works here.
            tracing::info!(
                "dropping a client's SSH_AUTH_SOCK: no socket at that path on this host"
            );
            overlay.remove("SSH_AUTH_SOCK");
        }
        // Names only; whether an agent socket arrived decides if git and gh
        // can authenticate over SSH (ADR-0005).
        tracing::info!(
            "environment overlay from a client: {} ({})",
            overlay.keys().cloned().collect::<Vec<_>>().join(", "),
            if overlay.contains_key("SSH_AUTH_SOCK") {
                "with an SSH agent"
            } else {
                "no SSH agent"
            }
        );
        self.environment.merge_env_overlay(overlay);
        self.overlay_arrived.send_replace(true);
    }

    pub(crate) async fn child_env(&self) -> Vec<(String, String)> {
        self.binaries
            .child_env(self.environment.overlay_env())
            .await
    }

    /// The required binaries missing after a fresh look, or none while a
    /// terminal or agent session runs here: only an idle runtime offers them
    /// as a reason to restart.
    pub async fn missing_required_binaries_when_idle(&self) -> Vec<BinaryKind> {
        let busy =
            !self.terminals.is_empty().await || !self.session_registry.live_ids().await.is_empty();
        if busy {
            return Vec::new();
        }
        self.binaries.redetect().await;
        self.binaries
            .status_all()
            .await
            .into_iter()
            .filter(is_missing_required)
            .map(|status| status.kind)
            .collect()
    }

    async fn missing_binary_appeared(&self, seen: &mut HashMap<BinaryKind, Look>) -> Appeared {
        self.binaries.read_machine_path().await;
        let mut appeared = Appeared::Nothing;
        for kind in BinaryKind::INSTALLABLE {
            // WHY: a client can be told a tool is missing before this loop first looks at it.
            if !seen.contains_key(&kind)
                && let Some((file, state)) = self.binaries.last_answer(kind).await
            {
                seen.insert(kind, Look { file, state });
            }
            let file = self.binaries.fingerprint(kind).await;
            if seen.get(&kind).is_some_and(|look| look.file == file) {
                continue;
            }
            let state = self.binaries.status(kind).await.state;
            let look = Look { file, state };
            appeared = appeared.max(look.since(seen.get(&kind)));
            seen.insert(kind, look);
        }
        appeared
    }

    async fn rescan_missing_binaries(&self, found: bool, seen: &mut HashMap<BinaryKind, Look>) {
        let before = self.binaries.status_all().await;
        if !found && !before.iter().any(is_missing_required) {
            return;
        }
        self.binaries.redetect().await;
        let after = self.binaries.status_all().await;
        let resolved = |all: &[BinaryStatus]| {
            all.iter()
                .map(|s| (s.kind, s.state.clone(), s.path.clone(), s.version.clone()))
                .collect::<Vec<_>>()
        };
        if !found && resolved(&before) == resolved(&after) {
            return;
        }
        for status in &after {
            if let Some(look) = seen.get_mut(&status.kind) {
                look.state = status.state.clone();
            }
        }
        log_binaries(&self.binaries).await;
        let _ = self.events.send(RuntimeEvent::BinariesChanged);
        if self.migrate_config_if_needed().await {
            let _ = self.events.send(RuntimeEvent::ConfigChanged);
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent> {
        self.events.subscribe()
    }

    pub fn worktree_root(&self) -> &Path {
        self.worktrees.root()
    }

    pub fn home_dir(&self) -> &Path {
        &self.environment.home_dir
    }

    pub async fn shutdown(&self) -> ShutdownReport {
        self.coordinator
            .shutdown(async move {
                let start = std::time::Instant::now();
                let deadline = start + shutdown::TEARDOWN_BUDGET;
                let mut tasks = std::mem::take(&mut *self.tasks.lock().await);
                tasks.extend(self.goal_runners.take_all());
                tasks.extend(self.merge_runners.take_all());
                tasks.extend(self.archive_runners.take_all());
                let (forced, forced_notices) = tokio::join!(
                    shutdown::stop_tasks(tasks, deadline),
                    self.land_stops(start + shutdown::STOP_LANDS, deadline),
                );
                let forced_tasks = forced
                    + forced_notices
                    + shutdown::stop_tasks(self.goal_runners.take_all(), deadline).await;

                self.pty_agents.server_stopping();
                let last = deadline.max(std::time::Instant::now() + shutdown::APP_SERVER_FLOOR);
                self.pty_agents.stop_app_servers(Some(last));
                let terminals = self.terminals.kill_all_blocking();
                self.session_actors.server_stopping();
                let decline_by = deadline.max(std::time::Instant::now() + shutdown::DECLINE_FLOOR);
                if tokio::time::timeout_at(decline_by.into(), self.decline_unread())
                    .await
                    .is_err()
                {
                    tracing::warn!("some unread messages were not handed back before the stop");
                }
                let sessions = self.session_registry.kill_all_blocking();
                let saved =
                    tokio::time::timeout_at(last.into(), self.session_actors.save_replies());
                if saved.await.is_err() {
                    tracing::warn!("some unfinished replies were not saved before the stop");
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if tokio::time::timeout(left, self.opencode.shutdown())
                    .await
                    .is_err()
                {
                    tracing::warn!(
                        "the opencode manager was still busy at shutdown; the next server reaps \
                         an opencode serve it left"
                    );
                    self.opencode.kill_blocking();
                }
                let count = |killed: Option<usize>| {
                    killed.map_or("an unknown number of (registry busy)".to_string(), |n| {
                        n.to_string()
                    })
                };
                tracing::info!(
                    "shutdown ended {} terminal(s) and {} agent session(s)",
                    count(terminals),
                    count(sessions)
                );

                ShutdownReport {
                    elapsed: start.elapsed(),
                    forced_process_count: forced_tasks,
                    task_failures: Vec::new(),
                }
            })
            .await
    }

    // WHY: a turn that ends here is not woken after the restart, so its spawner hears of it now or never.
    async fn land_stops(&self, by: std::time::Instant, deadline: std::time::Instant) -> usize {
        self.child_notices.server_stops();
        let _ = tokio::time::timeout_at(by.into(), self.session_actors.stops_landed()).await;
        let worker = self.notice_worker.lock().await.take();
        let forced = shutdown::stop_tasks(worker.into_iter().collect(), deadline).await;
        let handed_on = self.child_notices.hand_on_all();
        if tokio::time::timeout_at(deadline.into(), handed_on)
            .await
            .is_err()
        {
            tracing::warn!("some child notices were not handed on before the stop");
        }
        forced
    }

    async fn decline_unread(&self) {
        for (id, driver) in self.session_registry.live_drivers().await {
            let declined = driver.decline_unread();
            if declined.is_empty() {
                continue;
            }
            let ingress = self.session_actors.ingress(&id).await;
            for event in declined {
                let _ = ingress.send(event).await;
            }
            let _ = self.session_actors.settle_arrivals(&id).await;
        }
    }

    // WHY: after `shutdown` nothing here writes the profile, so the next server may take it while this
    // process finishes the runs its stop let go on (`process::finish_runs`).
    pub fn release_profile(&self) {
        self.db.close();
        drop(
            self.profile_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
    }

    pub fn shutdown_now(&self) {
        self.coordinator.shutdown_now(|| {
            self.pty_agents.server_stopping();
            self.pty_agents.stop_app_servers(None);
            self.terminals.kill_all_blocking();
            self.session_actors.server_stopping();
            self.session_registry.kill_all_blocking();
            self.opencode.kill_blocking();
        });
    }

    pub async fn migrate_config_if_needed(&self) -> bool {
        if !self.config.exists() {
            return false;
        }
        let needs = matches!(
            self.config.load().await,
            Err(ref e) if e.code() == "config_needs_migration"
        );
        if !needs {
            return false;
        }
        match self
            .config_cli
            .storage_info(&self.environment.home_dir)
            .await
        {
            Ok(_) => {
                self.config.invalidate().await;
                true
            }
            Err(e) => {
                tracing::warn!("config migration nudge failed: {e}");
                false
            }
        }
    }

    pub async fn rebuild_thoughts_index(&self) {
        // WHY: held to the end, so an overlapping rebuild can't install older roots after newer ones.
        let mut index_watch = self.watchers.index_watch.lock().await;
        let loaded = self.config.load().await;
        let was_stale = self.index_stale.swap(loaded.is_err(), Ordering::Relaxed);
        let roots = match loaded {
            Ok(loaded) => crate::index::thoughts_roots(&loaded.config, &self.environment.home_dir),
            Err(e) => {
                if !was_stale {
                    tracing::warn!("thoughts index left as it was: {e}");
                }
                return;
            }
        };

        // WHY: armed before the walk, so a change the walk misses reaches the index as an event.
        let watch = if roots.is_empty() {
            None
        } else {
            let events = self.events.clone();
            let callback = Box::new(move |event: crate::index::watcher::IndexEvent| {
                use crate::index::watcher::IndexEvent;
                let (update, ids) = match event {
                    IndexEvent::Updated { ids } => (ThoughtsIndexUpdateKind::Updated, ids),
                    IndexEvent::Removed { ids } => (ThoughtsIndexUpdateKind::Removed, ids),
                    IndexEvent::Rescanned => (ThoughtsIndexUpdateKind::Rescanned, Vec::new()),
                };
                let _ = events.send(RuntimeEvent::ThoughtsIndexUpdated { update, ids });
            });
            let watch_index = self.index.clone();
            let watch_roots = roots.clone();
            let armed = tokio::task::spawn_blocking(move || {
                crate::index::watcher::watch_roots(watch_index, watch_roots, callback)
            })
            .await;
            match armed {
                Ok(Ok(handle)) => Some(handle),
                Ok(Err(e)) => {
                    tracing::warn!("thoughts watcher failed to start: {e}");
                    None
                }
                Err(e) => {
                    tracing::warn!("thoughts watcher task failed: {e}");
                    None
                }
            }
        };
        // WHY: before the walk too, so events for a root the config dropped can't outlive the commit.
        if let Some(old) = std::mem::replace(&mut *index_watch, watch) {
            let _ = tokio::task::spawn_blocking(move || old.stop()).await;
        }

        let index = self.index.clone();
        let scan_roots = roots.clone();
        let started = std::time::Instant::now();
        let stats = tokio::task::spawn_blocking(move || index.full_scan(&scan_roots)).await;
        if let Ok(stats) = &stats {
            // Rescans follow every config change; only news reaches info.
            let changed = self.indexed_docs.swap(stats.indexed, Ordering::Relaxed) != stats.indexed;
            let summary = format!(
                "thoughts index: {} docs ({} skipped, {} errors) across {} roots in {:?}",
                stats.indexed,
                stats.skipped,
                stats.errors,
                roots.len(),
                started.elapsed()
            );
            if changed || stats.errors > 0 {
                tracing::info!("{summary}");
            } else {
                tracing::debug!("{summary}");
            }
        }

        let db = self.db.clone();
        let index = self.index.clone();
        let root_keys: Vec<String> = roots
            .iter()
            .map(|r| r.root.to_string_lossy().into_owned())
            .collect();
        let rekeyed = tokio::task::spawn_blocking(move || -> Result<usize> {
            let stamps = respell::moves(
                db.read_baseline_roots()?,
                root_keys.iter().map(String::as_str),
            );
            let docs = index.respelled(db.stored_doc_ids()?);
            if !stamps.is_empty() {
                db.rekey_read_baselines(&stamps)?;
            }
            if !docs.is_empty() {
                db.rekey_docs(&docs)?;
            }
            Ok(stamps.len() + docs.len())
        })
        .await;
        match rekeyed {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => tracing::info!("{n} stored doc key(s) now follow the index's spelling"),
            Ok(Err(e)) => tracing::warn!("stored doc keys not respelled: {e}"),
            Err(e) => tracing::warn!("doc key respell task failed: {e}"),
        }

        // Per root path, so a profile added or repointed later also starts read.
        let db = self.db.clone();
        let stamp_roots = roots.clone();
        let stamped = tokio::task::spawn_blocking(move || {
            let at = crate::store::now_ms();
            for root in stamp_roots.iter().filter(|r| r.root.is_dir()) {
                if let Err(e) = db.ensure_read_baseline(&root.root.to_string_lossy(), at) {
                    tracing::warn!(root = %root.root.display(), "read baseline not stamped: {e}");
                }
            }
        })
        .await;
        if let Err(e) = stamped {
            tracing::warn!("read baseline task failed: {e}");
        }

        let _ = self.events.send(RuntimeEvent::ThoughtsIndexUpdated {
            update: ThoughtsIndexUpdateKind::Rescanned,
            ids: Vec::new(),
        });
    }
}

pub(crate) struct Reaped {
    reaped: HashSet<i64>,
    pub(crate) running: HashSet<i64>,
}

pub(crate) async fn reap_orphans(db: &Db, orphans: &[(i64, String, f64)]) -> Reaped {
    use crate::process::{Identity, orphan};

    let mut told = Vec::new();
    let mut unread = HashSet::new();
    for (pid, session, spawned_at) in orphans {
        let row = match db.get_session(session) {
            Ok(Some(row)) => row,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!("session {session}: its orphan pid {pid} was not checked: {e}");
                continue;
            }
        };
        let Some(at) = u32::try_from(*pid).ok().filter(|p| *p > 1) else {
            continue;
        };
        let process = Identity::of(at);
        let Some(line) = orphan::cmdline(at) else {
            continue;
        };
        // A fork resumes under its own harness session id.
        let ours = std::iter::once(session.as_str())
            .chain(row.provider_session_id.as_deref())
            .any(|id| orphan::harness_orphan_matches(&line, row.harness, id));
        // A codex argv names no thread, so a pid that started after its record was reused.
        let reused = matches!(
            row.harness,
            crate::agent::Harness::Codex | crate::agent::Harness::Antigravity
        ) && !orphan::started_by(orphan::started_at_ms(at), *spawned_at);
        if !ours || reused {
            continue;
        }
        tracing::warn!("reaping orphan pid {pid} (session {session})");
        orphan::kill_group(at);
        match process {
            Some(process) => told.push(Told { process, line }),
            None => drop(unread.insert(*pid)),
        }
    }
    let reaped = pids_of(&told).chain(unread.iter().copied()).collect();
    let stubborn = outlasting(told).await;
    for told in stubborn.iter().filter(|told| told.is_ours()) {
        let pid = told.process.pid();
        tracing::warn!("orphan pid {pid} was still running after {ORPHAN_EXIT_WAIT:?}; killing it");
        orphan::force_kill_group(pid, Some(told.process));
    }
    let left = outlasting(stubborn).await;
    unread.retain(|pid| orphan::cmdline(*pid as u32).is_some());
    let running = pids_of(&left).chain(unread).collect();
    Reaped { reaped, running }
}

struct Told {
    process: crate::process::Identity,
    line: String,
}

impl Told {
    fn is_ours(&self) -> bool {
        self.process.runs()
            && crate::process::orphan::cmdline(self.process.pid()).as_ref() == Some(&self.line)
    }
}

fn pids_of(told: &[Told]) -> impl Iterator<Item = i64> {
    told.iter().map(|told| i64::from(told.process.pid()))
}

async fn outlasting(mut told: Vec<Told>) -> Vec<Told> {
    let deadline = tokio::time::Instant::now() + ORPHAN_EXIT_WAIT;
    loop {
        told.retain(|told| !told.process.is_gone());
        if told.is_empty() || tokio::time::Instant::now() >= deadline {
            return told;
        }
        tokio::time::sleep(ORPHAN_POLL).await;
    }
}

#[cfg(unix)]
fn is_agent_socket(path: &std::path::Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

// Windows agents are named pipes; there is nothing to stat.
#[cfg(not(unix))]
fn is_agent_socket(_: &std::path::Path) -> bool {
    true
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Appeared {
    Nothing,
    /// A runnable file showed up where one resolves.
    File,
    /// One reads as found already.
    Found,
}

struct Look {
    file: Option<BinaryFingerprint>,
    state: BinaryState,
}

impl Look {
    fn since(&self, last: Option<&Look>) -> Appeared {
        let changed =
            last.is_some_and(|last| last.state != BinaryState::Ok && last.state != self.state);
        match &self.file {
            _ if changed => Appeared::Found,
            Some(_) if self.state != BinaryState::Ok => Appeared::File,
            _ => Appeared::Nothing,
        }
    }
}

fn is_missing_required(status: &BinaryStatus) -> bool {
    !status.optional && status.state != BinaryState::Ok
}

/// Which binary and version each tool resolved to: a daemon sees a different
/// `PATH` than the user's shell, the usual cause of "works in my terminal".
async fn log_binaries(binaries: &BinaryResolver) {
    for status in binaries.status_all().await {
        tracing::info!(
            "binary {}: {:?} at {} ({}){}",
            status.name,
            status.state,
            status.path.as_deref().unwrap_or("nowhere"),
            status.version.as_deref().unwrap_or("no version"),
            if status.overridden {
                ", overridden"
            } else {
                ""
            }
        );
    }
    tracing::debug!(
        "search PATH: {}",
        binaries.augmented_path().await.to_string_lossy()
    );
}
