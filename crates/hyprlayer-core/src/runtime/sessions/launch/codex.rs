use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::SystemTime;

use hyprlayer_models::{PermissionMode, SessionEvent, Stage};
use sha2::{Digest, Sha256};

use crate::agent::{AgentDriver, EventWatch, Harness, Started};
use crate::agent_protections::ProtectionPolicy;
use crate::capability::CodexPolicy;
use crate::chat_agent::ChatAgentSnapshot;
use crate::claude::memory;
use crate::codex::launch::{
    AgentInputs, DeveloperInstructions, LaunchInputs, LaunchKind, LeadInputs, McpArgsInputs,
    ProtectInputs, ProtectedAgent,
};
use crate::codex::{self, CodexDriver, config_sets_developer_instructions};
use crate::error::{CoreError, Result};
use crate::lead;
use crate::process::binaries::{BinaryKind, parse_semver};
use crate::runtime::HyprlayerRuntime;
use crate::runtime::agent_control::inject;
use crate::runtime::lead_dirs;
use crate::skills;
use crate::store::Session;

use super::super::lead_codex_home::{CodexLeadAuth, LeadCodexHome, auth_mtime, record_last_launch};
use super::super::service::{SessionService, blocking, sync_codex_safe_config};
use super::{Launcher, lead_instructions};

pub(super) async fn start(launch: Launcher<'_>, policy: CodexPolicy) -> Result<Started> {
    let runtime = launch.runtime();
    let session = launch.session();
    let (inputs, own_auth) = gather_launch_inputs(launch, &policy).await?;
    let config = codex::launch::spawn_config(inputs);
    let developer_instructions = config.developer_instructions.clone();
    let resumed = config.resume.is_some();
    let (driver, rx) = CodexDriver::spawn(config).await?;
    if let Some(instructions) = developer_instructions {
        bring_instructions_current(runtime, &session.id, &driver, resumed, &instructions).await;
    }
    codex::launch::leave_saved_plan_mode(&driver);
    let watch = own_auth.map(|auth| codex_auth_watch(runtime.handle.clone(), auth));
    Ok(Started {
        driver: Arc::new(driver) as Arc<dyn AgentDriver>,
        events: rx,
        mode: Some(policy.permission_mode),
        watch,
    })
}

async fn gather_launch_inputs(
    launch: Launcher<'_>,
    policy: &CodexPolicy,
) -> Result<(LaunchInputs, Option<CodexLeadAuth>)> {
    let runtime = launch.runtime();
    let session = launch.session();
    let project_path = launch.project_path();
    let codex_bin = runtime.binaries.require(BinaryKind::Codex).await?;
    let add_dirs = launch.sessions.thoughts_add_dirs(project_path).await?;
    let lead = match session.lead {
        true => Some(prepare_lead(&launch, policy.permission_mode).await?),
        false => None,
    };
    let supports_mcp = match !session.lead && launch.link.is_some() {
        true => codex_supports_mcp(runtime).await,
        false => false,
    };
    let mcp_args = codex::launch::mcp_args(McpArgsInputs {
        session_id: &session.id,
        is_lead: session.lead,
        permission_mode: policy.permission_mode,
        codex_supports_mcp: supports_mcp,
        link: launch.link.as_ref(),
    })?;
    let base_env = runtime
        .child_env()
        .await
        .into_iter()
        .chain(launch.identity_env().iter().cloned())
        .collect();
    let (kind, own_auth) = match lead {
        Some((lead_inputs, lead_auth)) => (LaunchKind::Lead(lead_inputs), lead_auth),
        None => prepare_chat_agent(&launch, policy, &add_dirs).await?,
    };
    let skill_roots = skills::skill_roots(
        Some(Path::new(&session.cwd)),
        &runtime.skills().skill_home(),
    )
    .into_iter()
    .chain(launch.plugin_dir().map(|plugin| plugin.join("skills")))
    .collect();
    let instructions = read_developer_instructions(&launch).await;
    if launch.missing_resume_id() {
        tracing::warn!(
            "codex session {} has no recorded thread id; starting a new thread \
             (the model will not have the replayed history)",
            session.id
        );
    }
    Ok((
        LaunchInputs {
            codex_bin,
            cwd: PathBuf::from(&launch.params.session.cwd),
            posture: policy.posture,
            add_dirs,
            skill_roots,
            conversation: launch.conversation,
            model: launch.params.model.clone(),
            effort: launch.params.effort.clone(),
            base_env,
            mcp_args,
            instructions,
            kind,
        },
        own_auth,
    ))
}

async fn prepare_chat_agent(
    launch: &Launcher<'_>,
    policy: &CodexPolicy,
    add_dirs: &[PathBuf],
) -> Result<(LaunchKind, Option<CodexLeadAuth>)> {
    let Some(snap) = launch.chat_agent else {
        return Ok((LaunchKind::Chat(None), None));
    };
    let chat_policy = snap.protection_policy();
    let (protected, own_auth) = match !chat_policy.is_empty() {
        true => {
            let (protected, own_auth) =
                prepare_protected_agent(launch, snap, &chat_policy, policy, add_dirs).await?;
            (Some(protected), own_auth)
        }
        false => (None, None),
    };
    Ok((
        LaunchKind::Chat(Some(AgentInputs {
            limits: snap.limit_config(),
            mcp_servers: snap.mcp_servers.clone(),
            network_off: chat_policy.network_off,
            protected,
        })),
        own_auth,
    ))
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

async fn prepare_lead(
    launch: &Launcher<'_>,
    mode: PermissionMode,
) -> Result<(LeadInputs, Option<CodexLeadAuth>)> {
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
    // WHY: the user's exec-policy rules would run commands outside the sandbox, and codex has no
    // switch to ignore them; only the sign-in is shared with the user's own Codex home.
    let (home, own_auth) = prepare_isolated_codex_home(launch.sessions, session, || {
        refused(
            "the codex Lead needs file-based codex credentials (auth.json); sign in with file storage",
        )
    })
    .await?;
    Ok((
        LeadInputs {
            project_path: project_path.to_string(),
            home,
            scratch_env: (lead::LEAD_SCRATCH_ENV.into(), scratch),
            ctl: link.ctl.clone(),
            writable,
        },
        own_auth,
    ))
}

async fn prepare_protected_agent(
    launch: &Launcher<'_>,
    snap: &ChatAgentSnapshot,
    chat_policy: &ProtectionPolicy,
    policy: &CodexPolicy,
    add_dirs: &[PathBuf],
) -> Result<(ProtectedAgent, Option<CodexLeadAuth>)> {
    let runtime = launch.runtime();
    let session = launch.session();
    let (isolated_home, own_auth) = prepare_isolated_codex_home(launch.sessions, session, || {
        CoreError::ChatAgentSandboxUnavailable {
            name: snap.name.clone(),
            harness: Harness::Codex,
            detail: "protected Codex chats need file-based codex credentials (auth.json); sign in with file storage".into(),
        }
    })
    .await?;
    let protected = codex::launch::protect(
        ProtectInputs {
            agent_name: &snap.name,
            cwd: &session.cwd,
            project_path: launch.project_path(),
            home_dir: &runtime.environment.home_dir,
            codex_home: &runtime.paths.codex_home,
            isolated_home,
            add_dirs,
            base_posture: policy.posture,
            permission_mode: policy.permission_mode,
            policy: chat_policy,
            ctl: runtime
                .agent_control_endpoint
                .as_ref()
                .map(|endpoint| endpoint.ctl.as_path()),
            launch_dir: runtime.pty_agents.chat_launch_dir(),
        },
        |key| {
            runtime
                .environment
                .var(key)
                .map(|v| v.to_string_lossy().into_owned())
        },
    )?;
    Ok((protected, own_auth))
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

async fn read_developer_instructions(launch: &Launcher<'_>) -> DeveloperInstructions {
    let runtime = launch.runtime();
    let session = launch.session();
    match launch.lead_prompt {
        Some(prompt) => DeveloperInstructions::Lead(
            lead_instructions(runtime, session.harness, prompt, launch.project_path()).await,
        ),
        None => {
            let memory = memory_instructions(runtime, &session.workstream_id).await;
            let user_has_own_instructions = match session.stage == Stage::Implement {
                true => codex_config_sets_developer_instructions(runtime).await,
                false => false,
            };
            DeveloperInstructions::Chat {
                workstream_id: session.workstream_id.clone(),
                stage: session.stage,
                memory,
                user_has_own_instructions,
                agent_prompt: launch
                    .chat_agent
                    .and_then(|snap| snap.system_prompt_appendix(false)),
            }
        }
    }
}

async fn codex_config_sets_developer_instructions(runtime: &HyprlayerRuntime) -> bool {
    let codex_config = runtime.paths.codex_home.join("config.toml");
    blocking(move || {
        Ok(std::fs::read_to_string(&codex_config)
            .is_ok_and(|text| config_sets_developer_instructions(&text)))
    })
    .await
    .unwrap_or(true)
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
