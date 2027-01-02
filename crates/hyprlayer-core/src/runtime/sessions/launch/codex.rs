use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::SystemTime;

use hyprlayer_models::{PermissionMode, SessionEvent};
use sha2::{Digest, Sha256};

use crate::agent::{AgentDriver, CollabMode, Conversation, EventWatch, Harness, Started};
use crate::agent_protections::{ProtectionPolicy, resolve_confined_paths};
use crate::capability::CodexPolicy;
use crate::chat_agent::ChatAgentSnapshot;
use crate::claude::memory;
use crate::codex::{
    self, AgentSandbox, CodexDriver, LeadSandbox, PriorTurns, SpawnConfig as CodexSpawnConfig,
    config_sets_developer_instructions,
};
use crate::error::{CoreError, Result};
use crate::lead;
use crate::pipeline::{self, Stage};
use crate::process::binaries::{BinaryKind, parse_semver};
use crate::runtime::HyprlayerRuntime;
use crate::runtime::agent_control::inject;
use crate::runtime::agent_control::lead_sandbox::SANDBOX_CARGO_ENV;
use crate::runtime::lead_dirs;
use crate::skills;
use crate::store::Session;

use super::super::lead_codex_home::{CodexLeadAuth, LeadCodexHome, auth_mtime, record_last_launch};
use super::super::service::{SessionService, blocking, sync_codex_safe_config};
use super::{Launcher, combine_prompt_sections, lead_memory_index};

struct CodexLead {
    env: Vec<(String, String)>,
    args: Vec<String>,
    sandbox: LeadSandbox,
    own_auth: Option<CodexLeadAuth>,
}

struct ProtectedAgent {
    sandbox: AgentSandbox,
    env: Vec<(String, String)>,
    args: Vec<String>,
    own_auth: Option<CodexLeadAuth>,
}

struct PreparedCodex {
    codex_bin: PathBuf,
    add_dirs: Vec<PathBuf>,
    skill_roots: Vec<PathBuf>,
    env: Vec<(String, String)>,
    developer_instructions: Option<String>,
    lead: Option<LeadSandbox>,
    agent_sandbox: Option<AgentSandbox>,
    mcp_servers: Option<serde_json::Map<String, serde_json::Value>>,
    extra_args: Vec<String>,
}

pub(super) async fn start(launch: Launcher<'_>, policy: CodexPolicy) -> Result<Started> {
    let runtime = launch.runtime();
    let session = launch.session();
    let (prepared, own_auth) = prepare_codex(&launch, &policy).await?;
    let developer_instructions = prepared.developer_instructions.clone();
    let config = build_spawn_config(launch, policy.posture, prepared);
    let resumed = config.resume.is_some();
    let (driver, rx) = CodexDriver::spawn(config).await?;
    if let Some(instructions) = developer_instructions {
        bring_instructions_current(runtime, &session.id, &driver, resumed, &instructions).await;
    }
    // WHY: codex 0.156+ resumes a thread in its saved plan mode, and a relaunch never runs phase two to leave it.
    if driver.observed_collab_mode().as_deref() == Some("plan") {
        driver.set_collab_mode(Some(CollabMode::Default));
    }
    let watch = own_auth.map(|auth| codex_auth_watch(runtime.handle.clone(), auth));
    Ok(Started {
        driver: Arc::new(driver) as Arc<dyn AgentDriver>,
        events: rx,
        mode: Some(policy.permission_mode),
        watch,
    })
}

async fn prepare_codex(
    launch: &Launcher<'_>,
    policy: &CodexPolicy,
) -> Result<(PreparedCodex, Option<CodexLeadAuth>)> {
    let runtime = launch.runtime();
    let session = launch.session();
    let project_path = launch.project_path();
    let codex_bin = runtime.binaries.require(BinaryKind::Codex).await?;
    let add_dirs = launch.sessions.thoughts_add_dirs(project_path).await?;
    let lead = match session.lead {
        true => Some(codex_lead(launch, policy.permission_mode).await?),
        false => None,
    };
    let mut extra_args = mcp_args(launch, policy.permission_mode).await?;
    let mut env = runtime.child_env().await;
    env.extend(launch.identity_env().iter().cloned());
    if let Some(lead) = &lead {
        env.extend(lead.env.clone());
        extra_args.extend(lead.args.clone());
    }
    let chat_policy = launch
        .chat_agent
        .map(ChatAgentSnapshot::protection_policy)
        .unwrap_or_default();
    let (agent_sandbox, protected_own_auth) = match (&lead, launch.chat_agent) {
        (None, Some(snap)) if !chat_policy.is_empty() => {
            let protected =
                build_agent_sandbox(launch, snap, &chat_policy, policy, &add_dirs).await?;
            env.extend(protected.env);
            extra_args.extend(protected.args);
            (Some(protected.sandbox), protected.own_auth)
        }
        _ => (None, None),
    };
    if chat_policy.network_off {
        env.extend(
            SANDBOX_CARGO_ENV
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
    }
    let mcp_servers = match lead.is_none() && chat_policy.is_empty() {
        true => launch
            .chat_agent
            .and_then(ChatAgentSnapshot::codex_mcp_servers),
        false => None,
    };
    let skill_roots = skills::skill_roots(
        Some(Path::new(&session.cwd)),
        &runtime.skills().skill_home(),
    )
    .into_iter()
    .chain(launch.plugin_dir().map(|plugin| plugin.join("skills")))
    .collect();
    let developer_instructions = build_developer_instructions(launch).await;
    if launch.missing_resume_id() {
        tracing::warn!(
            "codex session {} has no recorded thread id; starting a new thread \
             (the model will not have the replayed history)",
            session.id
        );
    }
    let own_auth = lead
        .as_ref()
        .and_then(|lead| lead.own_auth.clone())
        .or(protected_own_auth);
    Ok((
        PreparedCodex {
            codex_bin,
            add_dirs,
            skill_roots,
            env,
            developer_instructions,
            lead: lead.map(|lead| lead.sandbox),
            agent_sandbox,
            mcp_servers,
            extra_args,
        },
        own_auth,
    ))
}

fn build_spawn_config(
    launch: Launcher<'_>,
    posture: crate::codex::CodexPosture,
    prepared: PreparedCodex,
) -> CodexSpawnConfig {
    let owed_cut = launch.conversation.owed_cut();
    let (resume, prior_turns) = match launch.conversation {
        Conversation::GoOn {
            id: Some(id),
            rewinds,
        } => (Some(id), rewinds.kept),
        Conversation::New | Conversation::StartOver(_) | Conversation::GoOn { id: None, .. } => {
            (None, PriorTurns::default())
        }
    };
    CodexSpawnConfig {
        codex_bin: prepared.codex_bin,
        cwd: PathBuf::from(&launch.params.session.cwd),
        posture,
        add_dirs: prepared.add_dirs,
        skill_roots: prepared.skill_roots,
        resume,
        prior_turns,
        owed_cut,
        model: launch.params.model.clone(),
        effort: launch.params.effort.clone(),
        ephemeral: false,
        env: prepared.env,
        developer_instructions: prepared.developer_instructions,
        lead: prepared.lead,
        agent_sandbox: prepared.agent_sandbox,
        mcp_servers: prepared.mcp_servers,
        disabled_mcp_servers: Vec::new(),
        extra_args: prepared.extra_args,
    }
    .with_agent_limits(
        launch
            .chat_agent
            .map(ChatAgentSnapshot::limit_config)
            .as_ref(),
    )
}

async fn mcp_args(launch: &Launcher<'_>, permission_mode: PermissionMode) -> Result<Vec<String>> {
    let session = launch.session();
    let Some(link) = &launch.link else {
        return Ok(Vec::new());
    };
    if !session.lead && !codex_supports_mcp(launch.runtime()).await {
        return Ok(Vec::new());
    }
    let read_only = !session.lead && permission_mode != PermissionMode::BypassPermissions;
    match inject::codex_mcp_args(&link.ctl, &link.identity_env, read_only) {
        Some(args) => Ok(args),
        None if session.lead => Err(CoreError::LeadCodexGuard {
            detail: "the agent-control tools could not be configured".into(),
        }),
        None => {
            tracing::info!(
                "codex session {} gets no MCP server: a value cannot be a TOML literal",
                session.id
            );
            Ok(Vec::new())
        }
    }
}

async fn codex_supports_mcp(runtime: &HyprlayerRuntime) -> bool {
    // WHY: the MCP `-c` keys were probed on codex 0.164; nothing proves older codex accepts them.
    let status = runtime.binaries.status(BinaryKind::Codex).await;
    let version = status.version.as_deref().and_then(parse_semver);
    let supported = version.is_some_and(|v| v >= inject::CODEX_HOOKS_MIN);
    if !supported {
        tracing::info!(
            "codex {} gets no MCP server: it predates 0.164",
            status.version.as_deref().unwrap_or("of unknown version")
        );
    }
    supported
}

async fn codex_lead(launch: &Launcher<'_>, mode: PermissionMode) -> Result<CodexLead> {
    let runtime = launch.runtime();
    let session = launch.session();
    let project_path = launch.project_path();
    let refused = |detail: &str| CoreError::LeadCodexGuard {
        detail: detail.to_string(),
    };
    launch.sessions.require_lead_codex_version().await?;
    let link = launch
        .link
        .as_ref()
        .ok_or_else(|| refused("agent control is not available"))?;
    let control = runtime.agent_control();
    let scratch = control
        .write_scope_of(&session.id, project_path)
        .await?
        .scratch;
    let writable = control
        .codex_sandbox_roots(&session.id, project_path, mode)
        .await?;
    // WHY: the user's exec-policy rules would run commands outside the sandbox, and codex has no switch to ignore them.
    let (home, own_auth) = prepare_isolated_codex_home(launch.sessions, session, || {
        refused(
            "the codex Lead needs file-based codex credentials (auth.json); sign in with file storage",
        )
    })
    .await?;
    let text = |path: &Path| path.to_string_lossy().into_owned();
    Ok(CodexLead {
        env: vec![
            ("CODEX_HOME".into(), text(&home)),
            (lead::LEAD_SCRATCH_ENV.into(), text(&scratch)),
            ("TMPDIR".into(), text(&scratch)),
        ],
        args: [
            format!(
                "projects.{}.trust_level='untrusted'",
                toml::Value::String(project_path.to_string())
            ),
            codex::FILE_SIGN_IN.to_string(),
        ]
        .into_iter()
        .flat_map(|pair| ["-c".to_string(), pair])
        .collect(),
        sandbox: LeadSandbox {
            guard: inject::codex_lead_guard_command(&link.ctl, project_path),
            writable,
        },
        own_auth,
    })
}

async fn build_agent_sandbox(
    launch: &Launcher<'_>,
    snap: &ChatAgentSnapshot,
    chat_policy: &ProtectionPolicy,
    policy: &CodexPolicy,
    add_dirs: &[PathBuf],
) -> Result<ProtectedAgent> {
    let runtime = launch.runtime();
    let session = launch.session();
    let project_path = launch.project_path();
    let (isolated_home, own_auth) = prepare_isolated_codex_home(launch.sessions, session, || {
        CoreError::ChatAgentSandboxUnavailable {
            name: snap.name.clone(),
            harness: Harness::Codex,
            detail: "protected Codex chats need file-based codex credentials (auth.json); sign in with file storage".into(),
        }
    })
    .await?;
    let env = vec![(
        "CODEX_HOME".into(),
        isolated_home.to_string_lossy().into_owned(),
    )];
    let args = trust_and_sign_in_args(&session.cwd, project_path);
    let confined_paths = match chat_policy.confined {
        true => Some(resolve_confined_paths(
            Path::new(&session.cwd),
            Path::new(project_path),
            add_dirs,
            &runtime.environment.home_dir,
            |k| {
                runtime
                    .environment
                    .var(k)
                    .map(|v| v.to_string_lossy().into_owned())
            },
            &snap.name,
            Harness::Codex,
        )?),
        false => None,
    };
    let (writable, readable, mut read_only_subpaths, mut deny_read) = match &confined_paths {
        Some(paths) => (
            paths.sandbox_write_roots(),
            paths.sandbox_read_roots(),
            paths.git_read_only_paths(),
            paths.secret_deny_read_paths(),
        ),
        None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
    };
    if chat_policy.confined {
        deny_read.push(isolated_home);
        deny_read.push(runtime.paths.codex_home.clone());
        let default_codex = runtime.environment.home_dir.join(".codex");
        if default_codex != runtime.paths.codex_home {
            deny_read.push(default_codex);
        }
    } else {
        read_only_subpaths.push(isolated_home);
        read_only_subpaths.push(runtime.paths.codex_home.clone());
    }
    let (guard, launch_dir) =
        build_agent_guard(runtime, snap, chat_policy, policy.permission_mode)?;
    Ok(ProtectedAgent {
        sandbox: AgentSandbox {
            agent_name: snap.name.clone(),
            base_posture: policy.posture,
            worktree: PathBuf::from(&session.cwd),
            add_dirs: add_dirs.to_vec(),
            network_off: chat_policy.network_off,
            confined: chat_policy.confined,
            writable,
            readable,
            read_only_subpaths,
            deny_read,
            guard,
            launch_dir,
        },
        env,
        args,
        own_auth,
    })
}

fn trust_and_sign_in_args(cwd: &str, project_path: &str) -> Vec<String> {
    let trust_pair = |p: &str| {
        let key = inject::toml_literal(p)
            .unwrap_or_else(|| toml::Value::String(p.to_string()).to_string());
        format!("projects.{key}.trust_level='untrusted'")
    };
    std::iter::once(trust_pair(cwd))
        .chain((project_path != cwd).then(|| trust_pair(project_path)))
        .chain(std::iter::once(codex::FILE_SIGN_IN.to_string()))
        .flat_map(|pair| ["-c".to_string(), pair])
        .collect()
}

fn build_agent_guard(
    runtime: &HyprlayerRuntime,
    snap: &ChatAgentSnapshot,
    chat_policy: &ProtectionPolicy,
    permission_mode: PermissionMode,
) -> Result<(Option<String>, Option<PathBuf>)> {
    if chat_policy.rules.is_empty() {
        return Ok((None, None));
    }
    let ctl_endpoint = runtime.agent_control_endpoint.as_ref().ok_or_else(|| {
        CoreError::ChatAgentSandboxUnavailable {
            name: snap.name.clone(),
            harness: Harness::Codex,
            detail: "the rule guard hook binary is unavailable".into(),
        }
    })?;
    let dir = runtime.pty_agents.chat_launch_dir();
    let guard_policy = crate::agent_helpers::HelperGuardPolicy {
        helper_name: snap.name.clone(),
        permission_mode: None,
        parent_mode: permission_mode,
        allowed_delegates: None,
        allowed_skills: None,
        safe_delegates: None,
        deny_all: false,
        rules: chat_policy.rules.clone(),
        confined_write_roots: None,
        confined_read_roots: None,
        protected_write_paths: Vec::new(),
        protected_read_paths: Vec::new(),
        network_off: false,
        strict_mcp: true,
        harness: Some(Harness::Codex),
    };
    let policy_json = serde_json::to_string(&guard_policy)
        .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
    let policy_path =
        write_private_launch_file(&dir, "codex-agent-guard.json", policy_json.as_bytes())?;
    let cmd = inject::codex_helper_guard_command(&ctl_endpoint.ctl, &policy_path);
    if cfg!(windows) && inject::toml_literal(&cmd).is_none() {
        return Err(CoreError::ChatAgentSandboxUnavailable {
            name: snap.name.clone(),
            harness: Harness::Codex,
            detail: "the rule guard hook path could not be quoted for Codex on Windows".into(),
        });
    }
    Ok((Some(cmd), Some(dir)))
}

async fn prepare_isolated_codex_home(
    sessions: &SessionService<'_>,
    session: &Session,
    missing_auth: impl FnOnce() -> CoreError,
) -> Result<(PathBuf, Option<CodexLeadAuth>)> {
    let runtime = sessions.runtime;
    let protected_agent = (!session.lead).then(|| {
        session
            .agent_name
            .clone()
            .unwrap_or_else(|| "agent".to_string())
    });
    if let Some(agent_name) = protected_agent.as_deref() {
        let home = lead_dirs::codex_home(&runtime.paths.app_data_dir, &session.id);
        let user_auth = runtime.paths.codex_home.join("auth.json");
        let name = agent_name.to_string();
        blocking(move || {
            prepare_protected_codex_dir(&home, &user_auth).map_err(|e| {
                CoreError::ChatAgentSandboxUnavailable {
                    name,
                    harness: Harness::Codex,
                    detail: format!("could not prepare the chat's Codex folder: {e}"),
                }
            })
        })
        .await?;
    }
    let LeadCodexHome {
        path: home,
        own_sign_in,
    } = sessions.place_lead_codex_home(session).await?;
    let own_auth = match own_sign_in {
        true => Some(
            prepare_own_sign_in_home(sessions, session, &home, protected_agent.as_deref()).await?,
        ),
        false => {
            prepare_linked_codex_home(runtime, &home, protected_agent, missing_auth).await?;
            None
        }
    };
    Ok((home, own_auth))
}

async fn prepare_own_sign_in_home(
    sessions: &SessionService<'_>,
    session: &Session,
    home: &Path,
    protected_agent: Option<&str>,
) -> Result<CodexLeadAuth> {
    let runtime = sessions.runtime;
    if let Some(agent_name) = protected_agent {
        let home_for_clean = home.to_path_buf();
        let name = agent_name.to_string();
        blocking(move || {
            sanitize_isolated_codex_home(&home_for_clean, true).map_err(|e| {
                CoreError::ChatAgentSandboxUnavailable {
                    name,
                    harness: Harness::Codex,
                    detail: format!("could not sanitize the chat's Codex folder: {e}"),
                }
            })
        })
        .await?;
    }
    sessions.sync_lead_codex_config(home).await?;
    sessions.require_lead_codex_sign_in(home).await?;
    let started_at = SystemTime::now();
    let launch_seq = runtime.lead_codex_sign_in.next_seq();
    let auth_home = home.to_path_buf();
    let lead_dir = lead_dirs::codex_home(&runtime.paths.app_data_dir, &session.id);
    let auth_mtime = blocking(move || {
        record_last_launch(&lead_dir, started_at);
        Ok(auth_mtime(&auth_home))
    })
    .await?;
    Ok(CodexLeadAuth {
        home: home.to_path_buf(),
        started_at,
        auth_mtime,
        launch_seq,
    })
}

async fn prepare_linked_codex_home(
    runtime: &HyprlayerRuntime,
    home: &Path,
    protected_agent: Option<String>,
    missing_auth: impl FnOnce() -> CoreError,
) -> Result<()> {
    let user_config = runtime.paths.codex_home.join("config.toml");
    let home_for_sync = home.to_path_buf();
    blocking(move || {
        let run = || -> std::io::Result<()> {
            if protected_agent.is_some() {
                sanitize_isolated_codex_home(&home_for_sync, false)?;
            }
            sync_codex_safe_config(&user_config, &home_for_sync)
        };
        run().map_err(|e| match protected_agent {
            Some(name) => CoreError::ChatAgentSandboxUnavailable {
                name,
                harness: Harness::Codex,
                detail: format!("could not prepare the chat's Codex folder: {e}"),
            },
            None => CoreError::Io(e),
        })
    })
    .await?;
    if !home.join("auth.json").is_file() {
        return Err(missing_auth());
    }
    Ok(())
}

async fn build_developer_instructions(launch: &Launcher<'_>) -> Option<String> {
    let runtime = launch.runtime();
    match launch.lead_prompt {
        Some(prompt) => Some(codex_lead_instructions(runtime, prompt, launch.project_path()).await),
        None => {
            let base = codex_developer_instructions(runtime, launch.session()).await;
            let agent_prompt = launch
                .chat_agent
                .and_then(|snap| snap.system_prompt_appendix(false));
            combine_prompt_sections(base, agent_prompt)
        }
    }
}

async fn codex_lead_instructions(
    runtime: &HyprlayerRuntime,
    prompt: &str,
    project_path: &str,
) -> String {
    let memory = lead_memory_index(runtime, project_path)
        .await
        .map_or_else(String::new, |index| {
            format!("\n## Project memory\n\nThe index of what is saved:\n\n{index}\n")
        });
    format!("{prompt}\n{}{memory}", lead::CODEX_NOTES)
}

async fn codex_developer_instructions(
    runtime: &HyprlayerRuntime,
    session: &Session,
) -> Option<String> {
    let memory = memory_instructions(runtime, &session.workstream_id).await;
    if session.stage != Stage::Implement {
        return memory;
    }
    let codex_config = runtime.paths.codex_home.join("config.toml");
    let user_has_own = blocking(move || {
        Ok(std::fs::read_to_string(&codex_config)
            .is_ok_and(|text| config_sets_developer_instructions(&text)))
    })
    .await
    .unwrap_or(true);
    if user_has_own {
        return memory;
    }
    let notes = pipeline::review_notes_instruction(&session.workstream_id);
    Some(match memory {
        Some(memory) => format!("{memory}\n\n{notes}"),
        None => notes,
    })
}

async fn memory_instructions(runtime: &HyprlayerRuntime, workstream_id: &str) -> Option<String> {
    let listing = runtime
        .workstreams()
        .project_memory(workstream_id)
        .await
        .ok()?;
    if listing.key_check == memory::MemoryKeyCheck::Mismatch {
        return None;
    }
    let dir = PathBuf::from(listing.dir);
    let codex_config = runtime.paths.codex_home.join("config.toml");
    blocking(move || {
        // WHY: a thread's developerInstructions replaces a configured developer_instructions
        // rather than merging (observed on codex 0.154.0), so a user who keeps their own gets no
        // memory instead of silently losing their rules.
        let user_has_own = std::fs::read_to_string(&codex_config)
            .is_ok_and(|text| config_sets_developer_instructions(&text));
        if user_has_own {
            return Ok(None);
        }
        Ok(memory::read_index(&dir).map(|index| memory::developer_instructions(&dir, &index)))
    })
    .await
    .ok()
    .flatten()
}

async fn bring_instructions_current(
    runtime: &HyprlayerRuntime,
    session_id: &str,
    driver: &CodexDriver,
    resumed: bool,
    instructions: &str,
) {
    // WHY: a resumed codex thread keeps its original developer instructions, so changed ones are
    // appended to its history and a failure leaves the hash to try again next launch.
    let hash = format!("{:x}", Sha256::digest(instructions.as_bytes()));
    let (db, id) = (runtime.db.clone(), session_id.to_string());
    let held = match blocking(move || db.session_instructions_hash(&id)).await {
        Ok(held) => held,
        Err(e) => {
            tracing::warn!("session {session_id}: could not read its instructions hash: {e}");
            return;
        }
    };
    if held.as_deref() == Some(hash.as_str()) {
        return;
    }
    if resumed {
        if let Err(e) = driver.replace_developer_instructions(instructions).await {
            tracing::warn!("session {session_id}: its thread keeps its old instructions: {e}");
            return;
        }
        tracing::info!("session {session_id}: gave its resumed thread the new instructions");
    }
    let (db, id) = (runtime.db.clone(), session_id.to_string());
    if let Err(e) = blocking(move || db.set_session_instructions_hash(&id, &hash)).await {
        tracing::warn!("session {session_id}: could not record its instructions hash: {e}");
    }
}

fn codex_auth_watch(runtime: Weak<HyprlayerRuntime>, auth: CodexLeadAuth) -> EventWatch {
    Box::new(move |event: &SessionEvent| {
        let Some(rt) = runtime.upgrade() else {
            return;
        };
        match event {
            SessionEvent::AssistantText {
                auth_required: true,
                ..
            } => rt.lead_codex_sign_in.mark_rejected(&auth),
            SessionEvent::TurnDone {
                turn_status: Some(status),
                ..
            } if status == "completed" => rt.lead_codex_sign_in.mark_working(&auth.home),
            _ => {}
        }
    })
}

fn is_codex_resume_state_file(name: &str) -> bool {
    name == "history.jsonl"
        || [
            "state_",
            "thread_history_",
            "turn_metadata_",
            "logs_",
            "goals_",
            "memories_",
            "queue_",
        ]
        .iter()
        .any(|prefix| {
            name.starts_with(prefix)
                && (name.ends_with(".sqlite")
                    || name.ends_with(".sqlite-wal")
                    || name.ends_with(".sqlite-shm")
                    || name.ends_with(".sqlite-journal"))
        })
}

fn prepare_protected_codex_dir(home: &Path, user_auth: &Path) -> std::io::Result<()> {
    let meta = match std::fs::symlink_metadata(home) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        lead_dirs::remove_path_force(home)?;
        return Ok(());
    }
    lead_dirs::ensure_dir_writable(home)?;
    if home.join("own-sign-in").is_file() {
        return Ok(());
    }
    let auth = home.join("auth.json");
    if let Ok(auth_meta) = std::fs::symlink_metadata(&auth) {
        let valid_link = auth_meta.file_type().is_symlink()
            && (std::fs::read_link(&auth).is_ok_and(|target| target == user_auth)
                || std::fs::canonicalize(&auth)
                    .and_then(|a| Ok(a == std::fs::canonicalize(user_auth)?))
                    .unwrap_or(false));
        if !valid_link {
            lead_dirs::remove_path_force(&auth)?;
        }
    }
    Ok(())
}

fn sanitize_isolated_codex_home(home: &Path, own_sign_in: bool) -> std::io::Result<()> {
    lead_dirs::ensure_dir_writable(home)?;
    for entry in std::fs::read_dir(home)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            lead_dirs::remove_path_force(&path)?;
            continue;
        };
        let keep = match name.as_str() {
            "auth.json" => true,
            "sessions" | "archived_sessions" => !meta.file_type().is_symlink() && meta.is_dir(),
            "own-sign-in" | "last-launch" | "settled-press.json" => {
                own_sign_in && !meta.file_type().is_symlink() && meta.is_file()
            }
            other if is_codex_resume_state_file(other) => {
                !meta.file_type().is_symlink() && meta.is_file()
            }
            _ => false,
        };
        if !keep {
            lead_dirs::remove_path_force(&path)?;
        }
    }
    Ok(())
}

fn write_private_launch_file(dir: &Path, name: &str, contents: &[u8]) -> Result<PathBuf> {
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
        std::io::Write::write_all(&mut file, contents)?;
    }
    #[cfg(not(unix))]
    {
        builder.create(dir)?;
        std::io::Write::write_all(&mut options.open(&path)?, contents)?;
    }
    Ok(path)
}
