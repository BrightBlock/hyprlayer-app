use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex as StdMutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{broadcast, mpsc, oneshot};

use super::protocol::{
    CodexPosture, CollabMode, Incoming, Steer, Translator, approval_reply, decode_line,
    keeps_configured_reviewer, question_reply,
};
use crate::codex::PriorTurns;
use crate::contract::driver::{
    AgentDriver, AskReply, AskTaken, KillFlag, LiveRewind, Message, OwedCut, Pace, UsageSoFar,
    declined_message, rewind_unsupported,
};
use crate::error::{CoreError, Result};
use crate::slash::{self, Protocol};
use hyprlayer_models::Harness;
use hyprlayer_models::session::{ClientRef, ExitOutcome, QuestionAnswers, SessionEvent};

const STDERR_RING_LINES: usize = 200;
const EVENT_CHANNEL_CAP: usize = 1024;
const STARTUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
const LEAD_PROFILE: &str = "hyprlayer-lead";
const LEAD_HOOK_MATCHER: &str = "Bash|apply_patch";
const AGENT_PROFILE: &str = "hyprlayer-agent";
const AGENT_HOOK_MATCHER: &str = "Bash";

const REQUEST_USER_INPUT_CONFIG: &str = "tools.experimental_request_user_input.enabled=true";
// Opt-in since codex 0.152; without it `turn/plan/updated` never fires.
pub(crate) const UPDATE_PLAN_CONFIG: &str = "tools.update_plan.enabled=true";
// Personal custom agents are still guarded independently of the stable
// multi-agent runtime in Codex 0.149.x. Set the documented agent registry gate
// so installed persona TOMLs are available in every Hyprlayer Codex session.
const AGENTS_ENABLED_CONFIG: &str = "agents.enabled=true";
// The app owns goals; a native one would continue turns we never sent.
pub(crate) const GOALS_DISABLED_CONFIG: &str = "features.goals=false";
const APP_SERVER_ARGS: [&str; 10] = [
    "app-server",
    "--stdio",
    "-c",
    AGENTS_ENABLED_CONFIG,
    "-c",
    REQUEST_USER_INPUT_CONFIG,
    "-c",
    UPDATE_PLAN_CONFIG,
    "-c",
    GOALS_DISABLED_CONFIG,
];

pub(crate) fn initialize_params() -> Value {
    json!({
        "clientInfo": {
            "name": "hyprlayer",
            "title": "Hyprlayer",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "capabilities": { "experimentalApi": true },
    })
}

// Under codex's own 90% mid-turn limit, so a Lead compacts as it goes idle first. A codex without
// the key only warns.
const LEAD_POST_TURN_COMPACT_PERCENT: u8 = 85;

/// A project's Lead: a read-only filesystem with network, and its guard on every shell call and patch.
#[derive(Debug, Clone)]
pub struct LeadSandbox {
    /// The PreToolUse hook command, trusted by hash for this thread only.
    pub guard: String,
    /// Its scratch folder and owned worktrees; never empty.
    pub writable: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexSandboxKind {
    ReadOnly,
    WorkspaceWrite,
    FullWriteOffline,
}

#[derive(Debug, Clone)]
struct CodexProfilePlan {
    filesystem: toml::Table,
    network_enabled: bool,
    expected_kind: CodexSandboxKind,
}

#[derive(Debug, Clone)]
pub struct AgentSandbox {
    pub agent_name: String,
    pub base_posture: CodexPosture,
    pub worktree: PathBuf,
    pub add_dirs: Vec<PathBuf>,
    pub network_off: bool,
    pub confined: bool,
    pub writable: Vec<PathBuf>,
    pub readable: Vec<PathBuf>,
    pub read_only_subpaths: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub guard: Option<String>,
    pub launch_dir: Option<PathBuf>,
}

pub struct SpawnConfig {
    pub codex_bin: PathBuf,
    pub cwd: PathBuf,
    pub posture: CodexPosture,
    pub add_dirs: Vec<PathBuf>,
    pub skill_roots: Vec<PathBuf>,
    pub resume: Option<String>,
    pub prior_turns: PriorTurns,
    pub owed_cut: Option<OwedCut>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub ephemeral: bool,
    pub env: Vec<(String, String)>,
    pub developer_instructions: Option<String>,
    pub lead: Option<LeadSandbox>,
    pub agent_sandbox: Option<AgentSandbox>,
    pub mcp_servers: Option<serde_json::Map<String, Value>>,
    pub disabled_mcp_servers: Vec<String>,
    /// Per-spawn `-c` pairs after the fixed app-server args.
    pub extra_args: Vec<String>,
}

impl SpawnConfig {
    pub fn with_agent_limits(
        mut self,
        limits: Option<&crate::agent_protections::AgentLimitConfig>,
    ) -> Self {
        let Some(limits) = limits.filter(|_| self.lead.is_none()) else {
            return self;
        };
        self.disabled_mcp_servers = limits.disabled_mcp_servers.clone();
        if self.agent_sandbox.is_none() {
            self.extra_args
                .extend(crate::codex::limits::disable_subagents_args(
                    !limits.has_agent_tool,
                ));
        }
        self
    }
}

type RpcReply = std::result::Result<Value, String>;

#[derive(Default)]
struct TurnSettings {
    model: Option<String>,
    effort: Option<String>,
    collab_mode: Option<CollabMode>,
    thread_model: Option<String>,
}

#[derive(Debug, Clone)]
struct ProtectedSandboxGuard {
    agent_name: String,
    network_off: bool,
    confined: bool,
}

impl ProtectedSandboxGuard {
    fn reason(&self) -> String {
        let desc = match (self.network_off, self.confined) {
            (true, true) => "offline and confined to the worktree",
            (true, false) => "offline",
            (false, true) => "confined to the worktree",
            (false, false) => "protected",
        };
        format!(
            "Refused: agent '{}' is {} and cannot run commands or grant permissions outside its sandbox.",
            self.agent_name, desc
        )
    }
}

struct Link {
    stdin: mpsc::WeakUnboundedSender<String>,
    events: broadcast::Sender<SessionEvent>,
    rpc_seq: AtomicU64,
    settings: StdMutex<TurnSettings>,
    pending: StdMutex<HashMap<u64, oneshot::Sender<RpcReply>>>,
    state: StdMutex<Translator>,
    protected_sandbox: Option<ProtectedSandboxGuard>,
}

pub struct CodexDriver {
    thread_id: String,
    stdin_tx: mpsc::UnboundedSender<String>,
    link: Arc<Link>,
    stderr_ring: Arc<StdMutex<Vec<String>>>,
    kill_flag: Arc<KillFlag>,
    killer: crate::process::TreeKiller,
    paginated: bool,
    rewound: bool,
    lead_write_roots: Option<Vec<PathBuf>>,
}

struct Opened {
    thread_id: String,
    model: Option<String>,
    paginated: bool,
    rewound: bool,
}

enum CutPoint {
    Before { turn: String, kept: usize },
    Past,
    Unknown,
}

impl CodexDriver {
    pub async fn spawn(config: SpawnConfig) -> Result<(Self, broadcast::Receiver<SessionEvent>)> {
        let startup = crate::codex::startup_lock().lock().await;

        let mut cmd = Command::new(&config.codex_bin);
        crate::process::appimage::scrub_tokio(&mut cmd);
        cmd.args(APP_SERVER_ARGS)
            .args(&config.extra_args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(lead) = &config.lead {
            cmd.args(lead.config_args());
        } else if let Some(sandbox) = &config.agent_sandbox {
            cmd.args(sandbox.config_args());
        }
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

        let agent_launch_dir = config
            .agent_sandbox
            .as_ref()
            .and_then(|s| s.launch_dir.clone());
        let mut child = match crate::process::spawn_supervised(&mut cmd) {
            Ok(child) => child,
            Err(e) => {
                if let Some(dir) = &agent_launch_dir {
                    let _ = std::fs::remove_dir_all(dir);
                }
                return Err(if e.kind() == std::io::ErrorKind::NotFound {
                    CoreError::BinaryMissing {
                        name: "codex".into(),
                    }
                } else {
                    CoreError::Io(e)
                });
            }
        };

        let killer = child.killer();
        let stdin = child.take_stdin().expect("stdin piped");
        let stdout = child.take_stdout().expect("stdout piped");
        let stderr = child.take_stderr().expect("stderr piped");

        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAP);
        let primary_rx = events_tx.subscribe();
        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel::<String>();
        let stderr_ring = Arc::new(StdMutex::new(Vec::<String>::new()));
        let kill_flag = Arc::new(KillFlag::default());
        let protected_sandbox = config
            .agent_sandbox
            .as_ref()
            .filter(|s| s.uses_profile())
            .map(|s| ProtectedSandboxGuard {
                agent_name: s.agent_name.clone(),
                network_off: s.network_off,
                confined: s.confined,
            });
        let link = Arc::new(Link {
            stdin: stdin_tx.downgrade(),
            events: events_tx,
            rpc_seq: AtomicU64::new(1),
            settings: StdMutex::new(TurnSettings {
                model: config.model.clone(),
                effort: config.effort.clone(),
                ..TurnSettings::default()
            }),
            pending: StdMutex::new(HashMap::new()),
            state: StdMutex::new(Translator::resumed(&config.prior_turns)),
            protected_sandbox,
        });

        tokio::spawn(write_loop(stdin, stdin_rx));
        tokio::spawn(stderr_loop(stderr, stderr_ring.clone()));
        tokio::spawn(read_and_wait(
            child,
            stdout,
            stderr_ring.clone(),
            kill_flag.clone(),
            link.clone(),
            agent_launch_dir,
        ));

        let driver = Self {
            thread_id: String::new(),
            stdin_tx,
            link,
            stderr_ring,
            kill_flag,
            killer,
            paginated: false,
            rewound: true,
            lead_write_roots: config.lead.as_ref().map(|lead| lead.writable.clone()),
        };

        let started = driver.handshake(&config).await;
        drop(startup);
        let Opened {
            thread_id,
            model,
            paginated,
            rewound,
        } = match started {
            Ok(v) => v,
            Err(e) => {
                driver.kill();
                return Err(e);
            }
        };

        driver.link.settings().thread_model = model.clone();
        let driver = Self {
            thread_id,
            paginated,
            rewound,
            ..driver
        };

        let _ = driver.link.events.send(SessionEvent::Init {
            provider_session_id: driver.thread_id.clone(),
            model,
            mcp_servers: None,
        });

        Ok((driver, primary_rx))
    }

    /// Appends instructions to the thread's history as a developer message. A resumed thread
    /// keeps the ones it started with: codex 0.174 ignores `thread/resume`'s
    /// `developerInstructions`.
    pub async fn replace_developer_instructions(&self, instructions: &str) -> Result<()> {
        let text = format!(
            "<hyprlayer-instructions-update>\nYour developer instructions changed. These replace every earlier version:\n\n{instructions}\n</hyprlayer-instructions-update>"
        );
        let item = json!({
            "type": "message",
            "role": "developer",
            "content": [{ "type": "input_text", "text": text }],
        });
        self.request(
            "thread/inject_items",
            json!({ "threadId": self.thread_id, "items": [item] }),
        )
        .await
        .map(drop)
    }

    pub(crate) fn rewound(&self) -> bool {
        self.rewound
    }

    pub(crate) fn lead_write_roots(&self) -> Option<&[PathBuf]> {
        self.lead_write_roots.as_deref()
    }

    /// Trust for exactly the injected guard, by the hash codex reports for it, in this thread only;
    /// the user's own codex settings are never written.
    async fn trust_lead_guard(&self, lead: &LeadSandbox, cwd: &Path) -> Result<Value> {
        let listing = self.request("hooks/list", json!({ "cwds": [cwd] })).await?;
        let hook = lead_hook(&listing, &lead.guard);
        let (key, hash) = hook
            .and_then(|hook| hook["key"].as_str().zip(hook["currentHash"].as_str()))
            .ok_or_else(|| lead_guard_error("codex did not load the Lead's guard hook"))?;
        Ok(json!({ "hooks.state": { (key): { "trusted_hash": hash, "enabled": true } } }))
    }

    async fn verify_lead(
        &self,
        lead: &LeadSandbox,
        env: &[(String, String)],
        thread: &Value,
        thread_id: &str,
    ) -> Result<()> {
        let tmpdir = env
            .iter()
            .rev()
            .find(|(key, _)| key == "TMPDIR")
            .map(|(_, dir)| Path::new(dir));
        if !lead_sandbox_matches(&thread["sandbox"], &lead.writable, tmpdir)
            || thread["activePermissionProfile"]["id"] != LEAD_PROFILE
            || thread["approvalPolicy"] != "never"
        {
            return Err(lead_guard_error(
                "codex did not apply the read-only filesystem with network and approval never",
            ));
        }
        let listing = self
            .request("hooks/list", json!({ "threadId": thread_id }))
            .await?;
        match lead_hook(&listing, &lead.guard) {
            Some(hook) if hook["trustStatus"] == "trusted" => Ok(()),
            _ => Err(lead_guard_error(
                "codex does not trust the Lead's guard hook",
            )),
        }
    }

    async fn trust_agent_guard(&self, sandbox: &AgentSandbox, cwd: &Path) -> Result<Option<Value>> {
        let Some(guard) = sandbox.guard.as_deref() else {
            return Ok(None);
        };
        let listing = self.request("hooks/list", json!({ "cwds": [cwd] })).await?;
        let hook = matching_hook(&listing, guard, AGENT_HOOK_MATCHER);
        let (key, hash) = hook
            .and_then(|hook| hook["key"].as_str().zip(hook["currentHash"].as_str()))
            .ok_or_else(|| CoreError::ChatAgentSandboxUnavailable {
                name: sandbox.agent_name.clone(),
                harness: Harness::Codex,
                detail: "codex did not load the agent's rule guard hook".into(),
            })?;
        Ok(Some(
            json!({ "hooks.state": { (key): { "trusted_hash": hash, "enabled": true } } }),
        ))
    }

    async fn verify_agent_sandbox(
        &self,
        sandbox: &AgentSandbox,
        thread: &Value,
        thread_id: &str,
    ) -> Result<()> {
        let err = |detail: &str| CoreError::ChatAgentSandboxUnavailable {
            name: sandbox.agent_name.clone(),
            harness: Harness::Codex,
            detail: detail.to_string(),
        };
        if let Some(plan) = build_codex_agent_profile(sandbox) {
            if thread["activePermissionProfile"]["id"] != AGENT_PROFILE {
                return Err(err("codex did not apply the agent permission profile"));
            }
            if !codex_sandbox_matches(
                &thread["sandbox"],
                plan.expected_kind,
                !plan.network_enabled,
            ) {
                let detail = match plan.expected_kind {
                    CodexSandboxKind::ReadOnly => {
                        "codex did not keep the read-only sandbox for this mode"
                    }
                    CodexSandboxKind::WorkspaceWrite if sandbox.confined => {
                        "codex did not apply worktree confinement"
                    }
                    CodexSandboxKind::WorkspaceWrite | CodexSandboxKind::FullWriteOffline => {
                        "codex did not turn network access off"
                    }
                };
                return Err(err(detail));
            }
        }
        if let Some(guard) = sandbox.guard.as_deref() {
            let listing = self
                .request("hooks/list", json!({ "threadId": thread_id }))
                .await?;
            match matching_hook(&listing, guard, AGENT_HOOK_MATCHER) {
                Some(hook) if hook["trustStatus"] == "trusted" => {}
                _ => return Err(err("codex does not trust the agent's rule guard hook")),
            }
        }
        Ok(())
    }

    async fn handshake(&self, config: &SpawnConfig) -> Result<Opened> {
        self.request("initialize", initialize_params()).await?;
        self.notify("initialized", json!({}))?;

        if !config.skill_roots.is_empty() {
            let roots: Vec<String> = config
                .skill_roots
                .iter()
                .map(|r| r.to_string_lossy().into_owned())
                .collect();
            let _ = self
                .request("skills/extraRoots/set", json!({ "extraRoots": roots }))
                .await;
        }

        let (method, mut params) = thread_params(config);
        let codex_config = self.read_codex_config(config).await?;
        if config.lead.is_none() && self.prefers_user_reviewer_with(codex_config.as_ref()).await {
            params["approvalsReviewer"] = json!("user");
        }
        crate::codex::limits::apply_disabled_mcp_servers(
            &mut params,
            codex_config.as_ref(),
            &config.disabled_mcp_servers,
            config
                .agent_sandbox
                .as_ref()
                .map_or("this agent", |s| s.agent_name.as_str()),
        )?;
        if let Some(lead) = &config.lead {
            params["config"] = self.trust_lead_guard(lead, &config.cwd).await?;
        } else if let Some(sandbox) = &config.agent_sandbox
            && let Some(trust) = self.trust_agent_guard(sandbox, &config.cwd).await?
        {
            merge_config_object(&mut params, trust);
        }

        let cut = match (&config.resume, &config.owed_cut) {
            (Some(thread_id), Some(cut)) => self.cut_point(thread_id, cut).await,
            _ => CutPoint::Past,
        };
        let forked = match &cut {
            CutPoint::Before { turn, kept } => self.fork_before(&params, turn, *kept).await,
            _ => None,
        };
        let rewound = forked.is_some() || matches!(cut, CutPoint::Past);
        let result = match forked {
            Some(result) => result,
            None => self.open_thread(method, params).await?,
        };
        let thread_id = result
            .get("thread")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::OutputParse {
                program: "codex".into(),
                detail: format!("{method} returned no thread id"),
            })?
            .to_string();
        if let Some(lead) = &config.lead {
            self.verify_lead(lead, &config.env, &result, &thread_id)
                .await?;
        } else if let Some(sandbox) = &config.agent_sandbox {
            self.verify_agent_sandbox(sandbox, &result, &thread_id)
                .await?;
        }
        let model = result
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| config.model.clone());
        let paginated = is_paginated(&result);
        if paginated {
            let turn_ids = self
                .thread_turn_ids(&thread_id, &result, &config.prior_turns)
                .await;
            self.link.state().turn_ids = turn_ids;
        }
        Ok(Opened {
            thread_id,
            model,
            paginated,
            rewound,
        })
    }

    /// The thread's turn ids, oldest first, or `None` when they do not match the
    /// session's user turns one for one.
    async fn thread_turn_ids(
        &self,
        thread_id: &str,
        response: &Value,
        prior: &PriorTurns,
    ) -> Option<Vec<String>> {
        let window = turn_ids_in(response.get("thread").and_then(|t| t.get("turns")));
        let cursor = response
            .get("turnsBackwardsCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        let older = match cursor {
            Some(cursor) => {
                self.listed_turn_ids(thread_id, Some(cursor), window)
                    .await?
            }
            None => window,
        };
        if older.len() == prior.turns() {
            return Some(older);
        }
        if older.len() == prior.messages {
            self.link.state().steered.clear();
            return Some(older);
        }
        tracing::info!(
            "codex thread {thread_id} holds {} turns but the session logged {}; \
             a rewind will not reach the model",
            older.len(),
            prior.turns()
        );
        None
    }

    async fn listed_turn_ids(
        &self,
        thread_id: &str,
        from: Option<String>,
        window: Vec<String>,
    ) -> Option<Vec<String>> {
        let mut seen: HashSet<String> = window.iter().cloned().collect();
        let mut older = Vec::new();
        let mut page_from = Some(from);
        while let Some(current) = page_from.take() {
            let mut params = json!({
                "threadId": thread_id,
                "sortDirection": "desc",
                "itemsView": "notLoaded",
            });
            if let Some(cursor) = &current {
                params["cursor"] = json!(cursor);
            }
            let page = match self.request("thread/turns/list", params).await {
                Ok(page) => page,
                Err(e) => {
                    tracing::warn!("codex thread {thread_id}: its turns could not be listed: {e}");
                    return None;
                }
            };
            older.extend(
                turn_ids_in(page.get("data"))
                    .into_iter()
                    .filter(|id| seen.insert(id.clone())),
            );
            page_from = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|next| current.as_deref() != Some(*next))
                .map(|next| Some(next.to_string()));
        }
        older.reverse();
        older.extend(window);
        Some(older)
    }

    async fn cut_point(&self, thread_id: &str, cut: &OwedCut) -> CutPoint {
        let Some(ids) = self.listed_turn_ids(thread_id, None, Vec::new()).await else {
            return CutPoint::Unknown;
        };
        // WHY: a revert codex carried out and never answered leaves nothing to cut.
        let turns = ids.len();
        let joined = cut.held.iter().flat_map(|held| &held.joined);
        let joined: HashSet<usize> = joined.copied().collect();
        let kept = cut.kept - joined.iter().filter(|&&at| at <= cut.kept).count();
        if turns == kept {
            return CutPoint::Past;
        }
        // WHY: codex forks whole turns, so a message that joined one has no turn to cut at.
        if joined.contains(&(cut.kept + 1)) {
            return CutPoint::Unknown;
        }
        let at = match cut.held.iter().any(|held| held.turns() == turns) {
            true => kept,
            false if cut.held_messages(turns) => cut.kept,
            false => return CutPoint::Unknown,
        };
        ids.into_iter()
            .nth(at)
            .map_or(CutPoint::Unknown, |turn| CutPoint::Before {
                turn,
                kept: at,
            })
    }

    async fn read_codex_config(&self, config: &SpawnConfig) -> Result<Option<Value>> {
        if config.lead.is_some() {
            return Ok(None);
        }
        match self
            .request(
                "config/read",
                json!({ "cwd": config.cwd.to_string_lossy() }),
            )
            .await
        {
            Ok(cfg) => Ok(Some(cfg)),
            Err(err) if !config.disabled_mcp_servers.is_empty() => {
                Err(CoreError::ChatAgentSandboxUnavailable {
                    name: config
                        .agent_sandbox
                        .as_ref()
                        .map_or_else(|| "this agent".into(), |s| s.agent_name.clone()),
                    harness: Harness::Codex,
                    detail: format!(
                        "Codex couldn't read its MCP configuration while MCP servers are switched off ({err})."
                    ),
                })
            }
            Err(_) => Ok(None),
        }
    }

    async fn prefers_user_reviewer_with(&self, config: Option<&Value>) -> bool {
        let requirements = self
            .request("configRequirements/read", json!({}))
            .await
            .ok();
        !keeps_configured_reviewer(config, requirements.as_ref())
    }

    async fn open_thread(&self, method: &str, params: Value) -> Result<Value> {
        let rpc_id = self.link.next_rpc_id();
        self.link.state().expect_root_thread_from(rpc_id);
        match self.request_with_id(rpc_id, method, params.clone()).await {
            Ok(result) => Ok(result),
            Err(CoreError::OutputParse { ref detail, .. })
                if params.get("approvalsReviewer").is_some()
                    && rejects_approvals_reviewer(detail) =>
            {
                let mut fallback = params;
                if let Some(obj) = fallback.as_object_mut() {
                    obj.remove("approvalsReviewer");
                }
                let retry_id = self.link.next_rpc_id();
                self.link.state().expect_root_thread_from(retry_id);
                self.request_with_id(retry_id, method, fallback).await
            }
            Err(e) => Err(e),
        }
    }

    // WHY: a codex that doesn't know `beforeTurnId` forks the whole thread, so the fork is counted.
    async fn fork_before(&self, params: &Value, turn: &str, kept: usize) -> Option<Value> {
        let mut params = params.clone();
        params["beforeTurnId"] = json!(turn);
        let forked = self
            .open_thread("thread/fork", params)
            .await
            .inspect_err(|e| tracing::warn!("codex could not fork before turn {turn}: {e}"))
            .ok()?;
        let thread_id = forked.pointer("/thread/id").and_then(Value::as_str)?;
        let held = self.listed_turn_ids(thread_id, None, Vec::new()).await?;
        (held.len() == kept).then_some(forked)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.link.events.subscribe()
    }

    /// Mid-turn, the message steers the running turn, as codex's own Enter
    /// does; its echo waits for codex to commit it at the next step.
    pub fn send_user_turn(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
    ) -> Result<()> {
        self.send(text, stage, prompt_name, client_message_id, Pace::Queued)
    }

    fn send(
        &self,
        text: &str,
        stage: Option<&str>,
        prompt_name: Option<&str>,
        client_message_id: Option<&str>,
        pace: Pace,
    ) -> Result<()> {
        let now = pace == Pace::Now;
        let echo = SessionEvent::UserMessage {
            text: text.to_string(),
            stage: stage.map(str::to_string),
            prompt_name: prompt_name.map(str::to_string),
            client_message_id: client_message_id.map(str::to_string),
            author: None,
            attachments: Vec::new(),
        };
        let command = prompt_name
            .is_none()
            .then(|| slash::protocol(&super::slash::SLASH, text))
            .flatten();
        let mut state = self.link.state();
        let in_turn = state.in_turn();
        if let Some((call, args)) = command {
            // Codex's TUI runs these only between turns: the sender resends it after this one.
            if let (true, Some(declined)) = (in_turn, declined_message(&echo)) {
                let stop = now.then(|| self.link.cut_for_waiting(&mut state)).flatten();
                drop(state);
                let _ = self.link.events.send(declined);
                stop.into_iter().for_each(|stop| self.link.write(stop));
                return Ok(());
            }
            drop(state);
            let _ = self.link.events.send(echo);
            return match call {
                Protocol::Init => self.start_turn(super::slash::CODEX_INIT_PROMPT),
                Protocol::Compact => self.command_turn(
                    "thread/compact/start",
                    json!({ "threadId": self.thread_id }),
                ),
                Protocol::Review => {
                    self.command_turn("review/start", review_params(&self.thread_id, args))
                }
            };
        }
        if let (true, Some(client)) = (in_turn, client_message_id) {
            if self.stdin_tx.is_closed() {
                return Err(stdin_closed());
            }
            state.hold(client.to_string(), text.to_string(), echo, pace);
            let stop = now.then(|| self.link.cut(&mut state)).flatten();
            let released = state.release(false);
            drop(state);
            stop.into_iter().for_each(|stop| self.link.write(stop));
            self.link.steer(released);
            return Ok(());
        }
        drop(state);
        let _ = self.link.events.send(echo);
        self.start_turn(text)
    }

    pub fn send_next_step(&self, message: Message<'_>) -> Result<()> {
        self.send_message(message, Pace::NextStep)
    }

    pub fn send_now(&self, message: Message<'_>) -> Result<()> {
        self.send_message(message, Pace::Now)
    }

    fn send_message(&self, message: Message<'_>, pace: Pace) -> Result<()> {
        let minted = uuid::Uuid::new_v4().to_string();
        let client = message.client_message_id.unwrap_or(&minted);
        self.send(message.text, None, message.prompt_name, Some(client), pace)
    }

    pub fn send_waiting_now(&self) -> Result<()> {
        let stop = {
            let mut state = self.link.state();
            (state.in_turn() && state.holds_a_persons())
                .then(|| self.link.cut_for_waiting(&mut state))
                .flatten()
        };
        stop.map_or(Ok(()), |stop| self.write(stop))
    }

    pub fn waiting(&self) -> Vec<String> {
        self.link.state().waiting()
    }

    pub fn cancel_queued_message(&self, client_message_id: &str) -> bool {
        self.link.state().withdraw(client_message_id)
    }

    fn start_turn(&self, text: &str) -> Result<()> {
        self.command_turn(
            "turn/start",
            self.link.turn_params(&self.thread_id, text_input(&[text])),
        )
    }

    fn command_turn(&self, method: &str, params: Value) -> Result<()> {
        let rpc_id = self.link.expect_turn();
        self.write(json!({ "id": rpc_id, "method": method, "params": params }))
    }

    pub fn set_model(&self, model: Option<String>) {
        self.link.settings().model = model;
    }

    pub fn set_effort(&self, effort: Option<String>) {
        self.link.settings().effort = effort;
    }

    pub fn set_collab_mode(&self, mode: Option<CollabMode>) {
        self.link.settings().collab_mode = mode;
    }

    pub fn observed_collab_mode(&self) -> Option<String> {
        self.link.state().collab_mode.clone()
    }

    pub fn respond_permission(
        &self,
        request_id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> Result<()> {
        let entry = self.link.state().pending_approvals.remove(request_id);
        let Some((rpc_id, kind)) = entry else {
            return Ok(());
        };
        let _ = self.link.events.send(SessionEvent::PermissionResolved {
            request_id: request_id.to_string(),
            allow,
            withdrawn: false,
            by: None,
        });
        self.reply(rpc_id, approval_reply(&kind, allow, message))
    }

    pub fn pending_requests(&self) -> Vec<String> {
        let s = self.link.state();
        s.pending_approvals
            .keys()
            .chain(s.pending_questions.keys())
            .cloned()
            .collect()
    }

    pub fn answer_question(&self, request_id: &str, answers: QuestionAnswers) -> Result<()> {
        let pending = self.link.state().pending_questions.remove(request_id);
        let Some(pending) = pending else {
            return Ok(());
        };
        let _ = self.link.events.send(SessionEvent::QuestionAnswered {
            request_id: request_id.to_string(),
            withdrawn: false,
            by: None,
        });
        let body = question_reply(&pending, &json!(answers));
        self.reply(pending.rpc_id.clone(), body)
    }

    pub fn reply_as(&self, request_id: &str, reply: AskReply, by: ClientRef) -> Result<AskTaken> {
        let mut state = self.link.state();
        let request = request_id.to_string();
        let taken = match reply {
            AskReply::Permission { allow, message } => state
                .pending_approvals
                .remove(request_id)
                .map(|(rpc_id, kind)| {
                    let event = SessionEvent::PermissionResolved {
                        request_id: request,
                        allow,
                        withdrawn: false,
                        by: Some(by),
                    };
                    (
                        event,
                        rpc_id,
                        approval_reply(&kind, allow, message.as_deref()),
                    )
                })
                .ok_or_else(|| state.pending_questions.contains_key(request_id)),
            AskReply::Answers(answers) => state
                .pending_questions
                .remove(request_id)
                .map(|pending| {
                    let event = SessionEvent::QuestionAnswered {
                        request_id: request,
                        withdrawn: false,
                        by: Some(by),
                    };
                    let body = question_reply(&pending, &json!(answers));
                    (event, pending.rpc_id, body)
                })
                .ok_or_else(|| state.pending_approvals.contains_key(request_id)),
        };
        drop(state);
        match taken {
            Ok((event, rpc_id, body)) => {
                let _ = self.link.events.send(event);
                self.reply(rpc_id, body).map(|()| AskTaken::Answered)
            }
            Err(true) => Ok(AskTaken::OtherKind),
            Err(false) => Ok(AskTaken::NotPending),
        }
    }

    pub fn interrupt(&self) -> Result<()> {
        let (stop, cancels) = {
            let mut guard = self.link.state();
            let state = &mut *guard;
            state.mark_waiting(false);
            let stop = self.link.cut(state);
            let approvals = state
                .pending_approvals
                .drain()
                .map(|(request_id, (rpc_id, kind))| {
                    (
                        SessionEvent::PermissionResolved {
                            request_id,
                            allow: false,
                            withdrawn: true,
                            by: None,
                        },
                        rpc_id,
                        approval_reply(&kind, false, None),
                    )
                });
            let questions = state
                .pending_questions
                .drain()
                .map(|(request_id, pending)| {
                    let body = question_reply(&pending, &json!({}));
                    (
                        SessionEvent::QuestionAnswered {
                            request_id,
                            withdrawn: true,
                            by: None,
                        },
                        pending.rpc_id,
                        body,
                    )
                });
            let cancels: Vec<_> = approvals.chain(questions).collect();
            (stop, cancels)
        };
        if let Some(stop) = stop {
            self.write(stop)?;
        }
        for (event, rpc_id, body) in cancels {
            let _ = self.link.events.send(event);
            let _ = self.reply(rpc_id, body);
        }
        Ok(())
    }

    pub async fn rewind_to_ordinal(&self, ordinal: usize) -> Result<LiveRewind> {
        let (method, params) = {
            let state = self.link.state();
            rewind_request(&self.thread_id, self.paginated, ordinal, &state)?
        };
        let answer = self.open_request(self.link.next_rpc_id(), method, params)?;
        match tokio::time::timeout(STARTUP_TIMEOUT, answer).await {
            Ok(Ok(Ok(_))) => {}
            // WHY: codex 0.156 removed thread/rollback; a legacy thread is forked at its next launch.
            Ok(Ok(Err(e))) if e.contains("unknown variant `thread/rollback`") => {
                return Err(rewind_unsupported());
            }
            Ok(Ok(Err(e))) => {
                return Err(CoreError::OutputParse {
                    program: "codex".into(),
                    detail: format!("{method}: {e}"),
                });
            }
            Ok(Err(_)) | Err(_) => return Ok(LiveRewind::Partly),
        }
        let mut state = self.link.state();
        state.rewound_to(ordinal);
        state.forget_steers();
        Ok(LiveRewind::Done)
    }

    pub async fn skills(&self) -> Result<Vec<String>> {
        let result = self.request("skills/list", json!({})).await?;
        Ok(result
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("skills").and_then(Value::as_array))
            .flatten()
            .filter_map(|skill| skill.get("name").and_then(Value::as_str))
            .map(str::to_string)
            .collect())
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

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub fn has_silent_turn(&self) -> bool {
        self.link.state().active_turn.is_some()
    }

    /// The thread's total, which a resumed driver already knows before its first turn.
    pub fn usage_so_far(&self) -> UsageSoFar {
        UsageSoFar {
            cost_usd: None,
            thread_tokens: self.link.state().thread_tokens,
        }
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr_ring
            .lock()
            .map(|r| r.join("\n"))
            .unwrap_or_default()
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.link.next_rpc_id();
        self.request_with_id(id, method, params).await
    }

    async fn request_with_id(&self, id: u64, method: &str, params: Value) -> Result<Value> {
        let rx = self.open_request(id, method, params)?;
        let replied = tokio::time::timeout(STARTUP_TIMEOUT, rx).await;
        let failed = |detail: String| CoreError::OutputParse {
            program: "codex".into(),
            detail,
        };
        match replied {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(e))) => Err(failed(format!("{method}: {e}"))),
            Ok(Err(_)) => {
                let tail = self.stderr_tail();
                Err(failed(if tail.is_empty() {
                    format!("{method}: codex app-server exited")
                } else {
                    format!("{method}: codex app-server exited: {tail}")
                }))
            }
            Err(_) => Err(failed(format!("{method}: timed out"))),
        }
    }

    fn open_request(
        &self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<oneshot::Receiver<RpcReply>> {
        let rx = self.link.expect_reply(id);
        self.write(json!({ "id": id, "method": method, "params": params }))?;
        Ok(rx)
    }

    fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.write(json!({ "method": method, "params": params }))
    }

    fn reply(&self, id: Value, result: Value) -> Result<()> {
        self.write(json!({ "id": id, "result": result }))
    }

    fn write(&self, value: Value) -> Result<()> {
        let mut line = value.to_string();
        line.push('\n');
        self.stdin_tx.send(line).map_err(|_| stdin_closed())
    }
}

fn stdin_closed() -> CoreError {
    CoreError::OutputParse {
        program: "codex".into(),
        detail: "session stdin is closed".into(),
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Link {
    fn state(&self) -> MutexGuard<'_, Translator> {
        lock(&self.state)
    }

    fn settings(&self) -> MutexGuard<'_, TurnSettings> {
        lock(&self.settings)
    }

    fn next_rpc_id(&self) -> u64 {
        self.rpc_seq.fetch_add(1, Ordering::SeqCst)
    }

    fn cut_for_waiting(&self, state: &mut Translator) -> Option<Value> {
        state.mark_waiting(true);
        self.cut(state)
    }

    fn cut(&self, state: &mut Translator) -> Option<Value> {
        let id = self.next_rpc_id();
        if state.active_turn.is_none() && state.turn_starting() {
            state.deferred_interrupt = Some(id);
        }
        state.interrupt_line(id)
    }

    fn write(&self, value: Value) {
        if let Some(stdin) = self.stdin.upgrade() {
            let _ = stdin.send(format!("{value}\n"));
        }
    }

    fn expect_reply(&self, id: u64) -> oneshot::Receiver<RpcReply> {
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        rx
    }

    fn turn_params(&self, thread_id: &str, input: Value) -> Value {
        turn_params(thread_id, input, &mut self.settings())
    }

    fn expect_turn(self: &Arc<Self>) -> u64 {
        let id = self.next_rpc_id();
        self.state().pending_turn_starts.insert(id);
        self.watch_start(id);
        id
    }

    fn watch_start(self: &Arc<Self>, id: u64) {
        let rx = self.expect_reply(id);
        let link = self.clone();
        tokio::spawn(async move {
            let Ok(Err(e)) = rx.await else {
                return;
            };
            let unread = {
                let mut s = link.state();
                match s.in_turn() {
                    true => Vec::new(),
                    false => s.decline_steers(),
                }
            };
            let failed = [
                SessionEvent::AssistantText {
                    text: format!("⚠ Codex request failed: {e}"),
                    parent_id: None,
                    injected: false,
                    auth_required: false,
                },
                SessionEvent::TurnDone {
                    cost_usd: None,
                    num_turns: None,
                    context_tokens: None,
                    turn_status: Some("failed".into()),
                    thread_tokens: None,
                    cut_by: None,
                },
            ];
            for event in unread.into_iter().chain(failed) {
                let _ = link.events.send(event);
            }
        });
    }

    fn steer(self: &Arc<Self>, released: Option<(String, Vec<Steer>)>) {
        let Some((turn, steers)) = released else {
            return;
        };
        let thread = self.state().root_thread_id().to_string();
        for Steer { client, text, .. } in steers {
            let id = self.next_rpc_id();
            let rx = self.expect_reply(id);
            self.write(json!({
                "id": id,
                "method": "turn/steer",
                "params": {
                    "threadId": thread,
                    "expectedTurnId": turn,
                    "clientUserMessageId": client,
                    "input": text_input(&[&text]),
                },
            }));
            let link = self.clone();
            tokio::spawn(async move {
                if let Ok(Err(e)) = rx.await {
                    tracing::debug!("codex refused a steer: {e}");
                    let echo = link.state().take_steer(&client);
                    if let Some(declined) = echo.as_ref().and_then(declined_message) {
                        let _ = link.events.send(declined);
                    }
                }
            });
        }
    }

    fn restart(self: &Arc<Self>, id: u64, unread: Vec<Steer>) {
        self.watch_start(id);
        let texts: Vec<&str> = unread.iter().map(|s| s.text.as_str()).collect();
        let thread = self.state().root_thread_id().to_string();
        let params = self.turn_params(&thread, text_input(&texts));
        self.write(json!({ "id": id, "method": "turn/start", "params": params }));
    }
}

fn thread_params(config: &SpawnConfig) -> (&'static str, Value) {
    let CodexPosture {
        approval_policy,
        sandbox,
        network_access,
    } = config.posture;
    let mut params = json!({
        "cwd": config.cwd.to_string_lossy(),
        "approvalPolicy": approval_policy,
        "sandbox": sandbox,
    });
    let uses_agent_profile = config
        .agent_sandbox
        .as_ref()
        .is_some_and(AgentSandbox::uses_profile);
    if config.lead.is_some() {
        params
            .as_object_mut()
            .expect("thread params object")
            .remove("sandbox");
        params["approvalPolicy"] = json!("never");
    } else if uses_agent_profile {
        params
            .as_object_mut()
            .expect("thread params object")
            .remove("sandbox");
        if approval_policy != "never" {
            params["approvalPolicy"] = json!({
                "granular": {
                    "sandbox_approval": false,
                    "rules": false,
                    "mcp_elicitations": false,
                    "request_permissions": false,
                }
            });
        }
    }
    if let Some(model) = &config.model {
        params["model"] = json!(model);
    }
    if let Some(instructions) = &config.developer_instructions {
        params["developerInstructions"] = json!(instructions);
    }
    let mut thread_config = serde_json::Map::new();
    if config.lead.is_none() && !uses_agent_profile && sandbox == "workspace-write" {
        let roots: Vec<String> = config
            .add_dirs
            .iter()
            .map(|d| d.to_string_lossy().into_owned())
            .collect();
        thread_config.insert(
            "sandbox_workspace_write".into(),
            json!({
                "network_access": network_access,
                "writable_roots": roots,
            }),
        );
    }
    if let Some(servers) = config.mcp_servers.as_ref().filter(|m| !m.is_empty()) {
        thread_config.insert("mcp_servers".into(), Value::Object(servers.clone()));
    }
    if !thread_config.is_empty() {
        params["config"] = Value::Object(thread_config);
    }
    match &config.resume {
        Some(thread_id) => {
            params["threadId"] = json!(thread_id);
            ("thread/resume", params)
        }
        None => {
            if config.ephemeral {
                params["ephemeral"] = json!(true);
            }
            ("thread/start", params)
        }
    }
}

fn merge_config_object(params: &mut Value, patch: Value) {
    let Some(entries) = patch.as_object() else {
        return;
    };
    let root = params.as_object_mut().expect("thread params object");
    let cfg = root
        .entry("config".to_string())
        .or_insert_with(|| json!({}));
    if !cfg.is_object() {
        *cfg = json!({});
    }
    cfg.as_object_mut()
        .expect("config object")
        .extend(entries.iter().map(|(k, v)| (k.clone(), v.clone())));
}

fn rejects_approvals_reviewer(detail: &str) -> bool {
    detail.contains("approvalsReviewer")
        && (detail.contains("unknown field") || detail.contains("unexpected"))
}

fn lead_guard_error(detail: &str) -> CoreError {
    CoreError::LeadCodexGuard {
        detail: detail.to_string(),
    }
}

impl LeadSandbox {
    fn config_args(&self) -> Vec<String> {
        let filesystem: toml::Table = std::iter::once((":root".to_string(), "read".into()))
            .chain(self.writable.iter().flat_map(|root| {
                let git = root.join(".git");
                let write = (root.to_string_lossy().into_owned(), "write".into());
                let read = git
                    .exists()
                    .then(|| (git.to_string_lossy().into_owned(), "read".into()));
                std::iter::once(write).chain(read)
            }))
            .collect();
        [
            format!("default_permissions='{LEAD_PROFILE}'"),
            format!(
                "permissions.{LEAD_PROFILE}.filesystem={}",
                toml::Value::Table(filesystem)
            ),
            format!("permissions.{LEAD_PROFILE}.network.enabled=true"),
            "features.hooks=true".to_string(),
            "features.multi_agent=false".to_string(),
            "features.multi_agent_v2=false".to_string(),
            "features.request_permissions_tool=false".to_string(),
            format!("model_post_turn_compact_threshold_percent={LEAD_POST_TURN_COMPACT_PERCENT}"),
            format!(
                "hooks.PreToolUse=[{{matcher='{LEAD_HOOK_MATCHER}',hooks=[{{type='command',command={},timeout=5,onFailure='block'}}]}}]",
                toml::Value::String(self.guard.clone())
            ),
        ]
        .into_iter()
        .flat_map(|pair| ["-c".to_string(), pair])
        .collect()
    }
}

/// The posture codex reports for the thread: writes in exactly `roots`, no other temp folder.
fn lead_sandbox_matches(sandbox: &Value, roots: &[PathBuf], tmpdir: Option<&Path>) -> bool {
    // codex stops reporting `$TMPDIR` as excluded once the profile writes it, as it does a scratch.
    let tmpdir_confined = sandbox["excludeTmpdirEnvVar"] == true
        || tmpdir.is_some_and(|dir| roots.iter().any(|root| root == dir));
    let reported = sandbox["writableRoots"].as_array();
    sandbox["type"] == "workspaceWrite"
        && sandbox["networkAccess"] == true
        && tmpdir_confined
        && sandbox["excludeSlashTmp"] == true
        && reported.is_some_and(|reported| {
            reported.len() == roots.len()
                && roots.iter().all(|root| reported.contains(&json!(root)))
        })
}

fn build_codex_agent_profile(sandbox: &AgentSandbox) -> Option<CodexProfilePlan> {
    if !sandbox.uses_profile() {
        return None;
    }
    let base_read_only = sandbox.base_posture.sandbox == "read-only";
    let base_full = sandbox.base_posture.sandbox == "danger-full-access";
    let base_network = sandbox.base_posture.network_access || base_full;
    let network_enabled = base_network && !sandbox.network_off;

    let mut filesystem = toml::Table::new();
    let expected_kind = match (base_read_only, base_full, sandbox.confined) {
        (true, _, false) => {
            filesystem.insert(":root".into(), "read".into());
            CodexSandboxKind::ReadOnly
        }
        (true, _, true) => {
            filesystem.insert(":minimal".into(), "read".into());
            for p in sandbox.readable.iter().chain(&sandbox.writable) {
                filesystem.insert(p.to_string_lossy().into_owned(), "read".into());
            }
            for p in &sandbox.deny_read {
                filesystem.insert(p.to_string_lossy().into_owned(), "none".into());
            }
            CodexSandboxKind::ReadOnly
        }
        (false, _, true) => {
            filesystem.insert(":minimal".into(), "read".into());
            for p in &sandbox.readable {
                filesystem.insert(p.to_string_lossy().into_owned(), "read".into());
            }
            for p in &sandbox.writable {
                filesystem.insert(p.to_string_lossy().into_owned(), "write".into());
            }
            for p in &sandbox.read_only_subpaths {
                filesystem.insert(p.to_string_lossy().into_owned(), "read".into());
            }
            for p in &sandbox.deny_read {
                filesystem.insert(p.to_string_lossy().into_owned(), "none".into());
            }
            CodexSandboxKind::WorkspaceWrite
        }
        (false, false, false) => {
            filesystem.insert(":root".into(), "read".into());
            filesystem.insert(
                sandbox.worktree.to_string_lossy().into_owned(),
                "write".into(),
            );
            for dir in &sandbox.add_dirs {
                filesystem.insert(dir.to_string_lossy().into_owned(), "write".into());
            }
            filesystem.insert(":tmpdir".into(), "write".into());
            filesystem.insert(":slash_tmp".into(), "write".into());
            for p in &sandbox.read_only_subpaths {
                filesystem.insert(p.to_string_lossy().into_owned(), "read".into());
            }
            CodexSandboxKind::WorkspaceWrite
        }
        (false, true, false) => {
            filesystem.insert(":root".into(), "write".into());
            // WHY: Linux Codex bubblewrap fails with EACCES scanning `/` when `:root=write` has any read-only carveout.
            #[cfg(not(target_os = "linux"))]
            for p in &sandbox.read_only_subpaths {
                filesystem.insert(p.to_string_lossy().into_owned(), "read".into());
            }
            CodexSandboxKind::FullWriteOffline
        }
    };

    Some(CodexProfilePlan {
        filesystem,
        network_enabled,
        expected_kind,
    })
}

fn codex_sandbox_matches(
    sandbox: &Value,
    expected_kind: CodexSandboxKind,
    must_block_network: bool,
) -> bool {
    match expected_kind {
        CodexSandboxKind::ReadOnly => {
            sandbox["type"] == "readOnly"
                && (!must_block_network || sandbox["networkAccess"] == false)
        }
        CodexSandboxKind::WorkspaceWrite => {
            sandbox["type"] == "workspaceWrite"
                && (!must_block_network || sandbox["networkAccess"] == false)
        }
        CodexSandboxKind::FullWriteOffline => {
            (sandbox["type"] == "workspaceWrite" && sandbox["networkAccess"] == false)
                || (sandbox["type"] == "externalSandbox"
                    && sandbox["networkAccess"] == "restricted")
        }
    }
}

impl AgentSandbox {
    fn uses_profile(&self) -> bool {
        self.network_off || self.confined
    }

    fn config_args(&self) -> Vec<String> {
        let mut pairs = Vec::new();
        if let Some(plan) = build_codex_agent_profile(self) {
            pairs.push(format!("default_permissions='{AGENT_PROFILE}'"));
            pairs.push(format!(
                "permissions.{AGENT_PROFILE}.filesystem={}",
                toml::Value::Table(plan.filesystem)
            ));
            pairs.push(format!(
                "permissions.{AGENT_PROFILE}.network.enabled={}",
                plan.network_enabled
            ));
            if !plan.network_enabled {
                pairs.push("web_search='disabled'".to_string());
            }
            pairs.push("features.request_permissions_tool=false".to_string());
        }
        pairs.push("agents.enabled=false".to_string());
        pairs.push("features.multi_agent=false".to_string());
        pairs.push("features.multi_agent_v2=false".to_string());
        if let Some(guard) = &self.guard {
            pairs.push("features.hooks=true".to_string());
            let command = crate::shell::toml_literal(guard)
                .unwrap_or_else(|| toml::Value::String(guard.clone()).to_string());
            pairs.push(format!(
                "hooks.PreToolUse=[{{matcher='{AGENT_HOOK_MATCHER}',hooks=[{{type='command',command={command},timeout=5,onFailure='block'}}]}}]"
            ));
        }
        pairs
            .into_iter()
            .flat_map(|pair| ["-c".to_string(), pair])
            .collect()
    }
}

fn lead_hook<'a>(listing: &'a Value, guard: &str) -> Option<&'a Value> {
    matching_hook(listing, guard, LEAD_HOOK_MATCHER)
}

fn matching_hook<'a>(listing: &'a Value, guard: &str, matcher: &str) -> Option<&'a Value> {
    listing["data"]
        .as_array()?
        .iter()
        .filter_map(|entry| entry["hooks"].as_array())
        .flatten()
        .find(|hook| {
            hook["source"] == "sessionFlags"
                && hook["eventName"] == "preToolUse"
                && hook["handlerType"] == "command"
                && hook["command"] == guard
                && hook["matcher"] == matcher
                && hook["enabled"] == true
        })
}

pub fn config_sets_developer_instructions(config_toml: &str) -> bool {
    toml::from_str::<toml::Table>(config_toml).is_ok_and(|config| {
        config
            .get("developer_instructions")
            .is_some_and(toml::Value::is_str)
    })
}

fn turn_params(thread_id: &str, input: Value, settings: &mut TurnSettings) -> Value {
    let mut params = json!({ "threadId": thread_id, "input": input });
    let collab_mode = settings.collab_mode.take();
    let model = settings.model.as_deref();
    if let Some(model) = model {
        params["model"] = json!(model);
    }
    if let Some(effort) = &settings.effort {
        params["effort"] = json!(effort);
    }
    if let (Some(mode), Some(m)) = (collab_mode, model.or(settings.thread_model.as_deref())) {
        params["collaborationMode"] = json!({
            "mode": mode.as_str(),
            "settings": { "model": m },
        });
    }
    params
}

/// `/review` with no arguments reviews the working tree; with some, they are its instructions.
fn review_params(thread_id: &str, instructions: &str) -> Value {
    let target = match instructions {
        "" => json!({ "type": "uncommittedChanges" }),
        text => json!({ "type": "custom", "instructions": text }),
    };
    json!({ "threadId": thread_id, "target": target, "delivery": "inline" })
}

fn text_input(texts: &[&str]) -> Value {
    texts
        .iter()
        .map(|text| json!({ "type": "text", "text": text, "text_elements": [] }))
        .collect()
}

// A schema default: a thread without the field is legacy.
fn is_paginated(response: &Value) -> bool {
    response
        .get("thread")
        .and_then(|t| t.get("historyMode"))
        .and_then(Value::as_str)
        == Some("paginated")
}

fn turn_ids_in(turns: Option<&Value>) -> Vec<String> {
    turns
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|turn| turn.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

// Paginated threads reject thread/rollback, so they revert by turn id.
fn rewind_request(
    thread_id: &str,
    paginated: bool,
    ordinal: usize,
    state: &Translator,
) -> Result<(&'static str, Value)> {
    let turn = state
        .turn_of(ordinal)
        .ok_or_else(|| CoreError::OutputParse {
            program: "codex".into(),
            detail: "that message joined a running turn, and codex reverts whole turns".into(),
        })?;
    if !paginated {
        let num_turns = rollback_count(turn, state.turns())?;
        return Ok((
            "thread/rollback",
            json!({ "threadId": thread_id, "numTurns": num_turns }),
        ));
    }
    let ids = state
        .turn_ids
        .as_deref()
        .ok_or_else(|| CoreError::OutputParse {
            program: "codex".into(),
            detail: "this thread's turns do not match the session's user turns".into(),
        })?;
    let before = &ids[turn_index(turn, ids.len())?];
    Ok((
        "thread/revert",
        json!({ "threadId": thread_id, "beforeTurnId": before }),
    ))
}

fn rollback_count(ordinal: usize, total: usize) -> Result<u64> {
    Ok((total - turn_index(ordinal, total)?) as u64)
}

fn turn_index(ordinal: usize, total: usize) -> Result<usize> {
    let unsupported = |detail: &str| CoreError::OutputParse {
        program: "codex".into(),
        detail: detail.to_string(),
    };
    if ordinal == 0 {
        return Err(unsupported("turn ordinals are 1-based"));
    }
    if ordinal > total {
        return Err(unsupported(
            "that turn predates this session's live generation",
        ));
    }
    Ok(ordinal - 1)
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

async fn read_and_wait(
    mut child: crate::process::SupervisedChild,
    stdout: tokio::process::ChildStdout,
    stderr_ring: Arc<StdMutex<Vec<String>>>,
    kill_flag: Arc<KillFlag>,
    link: Arc<Link>,
    launch_dir: Option<PathBuf>,
) {
    let mut lines = BufReader::new(stdout).lines();
    let mut clean_exit = false;

    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let Some(incoming) = decode_line(&line) else {
                    // Recorded like claude's unrecognised lines, so the store
                    // shows what codex versions actually send.
                    if !line.trim().is_empty() {
                        tracing::debug!(
                            "codex sent a line that is not JSON-RPC ({} bytes)",
                            line.len()
                        );
                        let _ = link.events.send(SessionEvent::ProtocolError {
                            detail: "codex sent output the app could not read".into(),
                            raw: line.chars().take(2000).collect(),
                        });
                    }
                    continue;
                };
                clean_exit |= route_incoming(incoming, &link);
            }
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("reading codex output failed: {e}");
                break;
            }
        }
    }

    for (_, tx) in lock(&link.pending).drain() {
        let _ = tx.send(Err("codex app-server exited".into()));
    }

    let status = child.wait().await;
    if let Some(dir) = launch_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    let code = status.as_ref().ok().and_then(|s| s.code());
    let stderr_tail = stderr_ring.lock().map(|r| r.join("\n")).unwrap_or_default();

    let outcome = kill_flag.outcome().unwrap_or_else(|| match &status {
        Ok(s) if s.success() || clean_exit => ExitOutcome::Completed,
        Ok(s) => crate::process::exit::outcome_from_status(s),
        Err(_) => ExitOutcome::SpawnFailed,
    });

    let _ = link.events.send(SessionEvent::Exited {
        outcome,
        code,
        stderr_tail,
    });
}

fn route_incoming(incoming: Incoming, link: &Arc<Link>) -> bool {
    match incoming {
        Incoming::Response { id, result } => {
            link.state().observe_response(id, &result);
            let waiter = lock(&link.pending).remove(&id);
            if let Some(tx) = waiter {
                let _ = tx.send(result);
            }
            false
        }
        Incoming::Notification { method, params } => {
            let (closes_root, mut out, stop, released, restart) = {
                let mut s = link.state();
                let closes_root = method == "thread/closed" && !s.is_child_thread(&params);
                let out = s.notification(&method, &params);
                let stop = s.started_turn_interrupt();
                let released = s.release_after(&method, &params);
                let restart = (method == "turn/completed" && s.accepts_notification(&params))
                    .then(|| s.take_restart())
                    .flatten()
                    .map(|unread| {
                        let id = link.next_rpc_id();
                        s.pending_turn_starts.insert(id);
                        (id, unread)
                    });
                (closes_root, out, stop, released, restart)
            };
            if let Some(stop) = stop {
                link.write(stop);
            }
            link.steer(released);
            if let Some((_, unread)) = &restart {
                out.extend(unread.iter().map(|steer| steer.echo.clone()));
            }
            for event in out {
                let _ = link.events.send(event);
            }
            if let Some((id, unread)) = restart {
                link.restart(id, unread);
            }
            closes_root
        }
        Incoming::ServerRequest { id, method, params } => {
            if let Some(guard) = &link.protected_sandbox
                && is_codex_sandbox_escape_request(&method, &params)
            {
                decline_protected_request(link, &id, &method, &guard.reason());
                return false;
            }
            // Child-thread requests must remain routable: their agent cannot
            // continue until an approval or user-input response is delivered.
            let out = link.state().server_request(&id, &method, &params);
            if out.is_empty() {
                auto_decline(link, &id, &method);
            }
            for event in out {
                let _ = link.events.send(event);
            }
            false
        }
    }
}

fn is_codex_sandbox_escape_request(method: &str, _params: &Value) -> bool {
    matches!(
        method,
        "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "execCommandApproval"
            | "applyPatchApproval"
    )
}

fn decline_protected_request(link: &Link, id: &Value, method: &str, reason: &str) {
    tracing::info!("codex protected chat declined {method} (request {id}): {reason}");
    let result = match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({ "decision": "decline" })
        }
        "item/permissions/requestApproval" => {
            json!({ "permissions": {}, "scope": "turn" })
        }
        "execCommandApproval" | "applyPatchApproval" => json!({
            "decision": { "denied": { "rejection": reason } }
        }),
        _ => json!({}),
    };
    link.write(json!({ "id": id, "result": result }));
}

fn auto_decline(link: &Link, id: &Value, method: &str) {
    tracing::warn!(
        "codex asked for {method} (request {id}), which the app does not handle; declined"
    );
    let result = match method {
        "mcpServer/elicitation/request" => json!({ "action": "decline" }),
        "item/tool/requestUserInput" => json!({ "answers": {} }),
        "execCommandApproval" | "applyPatchApproval" => json!({
            "decision": { "denied": { "rejection": "unsupported by this client" } }
        }),
        _ => json!({}),
    };
    link.write(json!({ "id": id, "result": result }));
}

impl AgentDriver for CodexDriver {
    fn rewound(&self) -> bool {
        self.rewound()
    }
    fn waiting(&self) -> Vec<String> {
        self.waiting()
    }
    fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.subscribe()
    }
    fn observed_collab_mode(&self) -> Option<String> {
        self.observed_collab_mode()
    }
    fn lead_write_roots(&self) -> Option<&[std::path::PathBuf]> {
        self.lead_write_roots()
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
        Box::pin(async move { Ok(self.cancel_queued_message(client_message_id)) })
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
    fn set_model(&self, model: Option<String>) {
        self.set_model(model)
    }
    fn set_effort(&self, effort: Option<String>) {
        self.set_effort(effort)
    }
    fn set_collab_mode(&self, mode: Option<CollabMode>) {
        self.set_collab_mode(mode)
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
    fn interrupt(&self) -> Result<()> {
        self.interrupt()
    }
    fn usage_so_far(&self) -> UsageSoFar {
        self.usage_so_far()
    }
    fn has_silent_turn(&self, _after_init: bool) -> bool {
        self.has_silent_turn()
    }
    fn rewind_to_ordinal<'a>(
        &'a self,
        ordinal: usize,
    ) -> Pin<Box<dyn Future<Output = Result<LiveRewind>> + Send + 'a>> {
        Box::pin(self.rewind_to_ordinal(ordinal))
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
