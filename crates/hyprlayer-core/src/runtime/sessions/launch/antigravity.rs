use std::path::{Path, PathBuf};
use std::sync::Arc;

use hyprlayer_models::RuntimeEvent;

use crate::agent::{self, AgentDriver, Harness, LeadAskCheck, Started};
use crate::antigravity::launch::{
    ChatLaunch, LaunchInputs, LaunchKind, LeadAskFactory, LeadLaunch, build_spawn_config,
    missing_lead_guard_ctl,
};
use crate::antigravity::{AgyDriver, AgyPosture, Debt, stop_note::debt_after};
use crate::capability::AntigravityPolicy;
use crate::chat_agent::ChatAgentSnapshot;
use crate::error::Result;
use crate::lead;
use crate::pipeline;
use crate::process::binaries::{BinaryKind, parse_semver};
use crate::runtime::HyprlayerRuntime;
use crate::store::Session;

use super::super::service::blocking;
use super::{Launcher, combine_prompt_sections, lead_memory_index};

pub(super) async fn start(launch: Launcher<'_>, policy: AntigravityPolicy) -> Result<Started> {
    let runtime = launch.runtime();
    let session = launch.session();
    let project_path = launch.project_path();
    let AntigravityPolicy {
        permission_mode,
        posture,
        review_notes,
    } = policy;

    let bin = runtime.binaries.require(BinaryKind::Antigravity).await?;
    let add_dirs = launch.sessions.thoughts_add_dirs(project_path).await?;
    let thoughts_roots = add_dirs.clone();
    let mcp_servers = launch
        .link
        .as_ref()
        .map(|link| {
            vec![crate::antigravity::inject::antigravity_acp_mcp_server(
                &link.ctl,
                &link.identity_env,
            )]
        })
        .unwrap_or_default();
    let env = runtime
        .child_env()
        .await
        .into_iter()
        .chain(launch.identity_env().iter().cloned())
        .collect();
    let plugin_dir = launch.plugin_dir().map(Path::to_path_buf);

    let kind = match session.lead {
        true => build_lead_launch(&launch).await?,
        false => LaunchKind::Chat(build_chat_launch(
            runtime,
            session,
            posture,
            launch.params.report_only,
            review_notes,
            thoughts_roots,
            launch.chat_agent,
        )),
    };

    let resume_session = launch.conversation.id().map(str::to_string);
    if launch.missing_resume_id() {
        tracing::warn!(
            "antigravity session {} has no recorded conversation id; starting a new one",
            session.id
        );
    }
    let prior_thread_tokens = match launch.params.resume {
        true => {
            let (db, sid) = (runtime.db.clone(), session.id.clone());
            blocking(move || db.session_last_thread_tokens(&sid))
                .await
                .unwrap_or(0)
        }
        false => 0,
    };
    let owed = match &resume_session {
        Some(_) => owed_stop_note(runtime, &session.id).await,
        None => Debt::None,
    };
    let on_title = session_title_callback(runtime, session);
    let spawn_config = build_spawn_config(LaunchInputs {
        agy_bin: bin,
        session_id: session.id.clone(),
        cwd: PathBuf::from(&session.cwd),
        project_path: PathBuf::from(project_path),
        home_dir: runtime.environment.home_dir.clone(),
        stage: session.stage,
        permission_mode,
        add_dirs,
        env,
        plugin_dir,
        launch_dir: runtime.pty_agents.chat_launch_dir(),
        mcp_servers,
        resume: resume_session,
        prior_thread_tokens,
        owed,
        owed_cut: launch.conversation.owed_cut(),
        model: launch.params.model.clone(),
        effort: launch.params.effort.clone(),
        on_title: Some(on_title),
        kind,
    })?;
    let (driver, rx) = AgyDriver::spawn(spawn_config).await?;
    Ok(Started {
        driver: Arc::new(driver) as Arc<dyn AgentDriver>,
        events: rx,
        mode: Some(permission_mode),
        watch: None,
    })
}

async fn build_lead_launch(launch: &Launcher<'_>) -> Result<LaunchKind> {
    let runtime = launch.runtime();
    let session = launch.session();
    let project_path = launch.project_path();
    require_lead_version(runtime, session.harness).await?;
    let scratch = runtime
        .agent_control()
        .write_scope_of(&session.id, project_path)
        .await?
        .scratch;
    let ep = runtime
        .agent_control_endpoint
        .as_ref()
        .ok_or_else(missing_lead_guard_ctl)?;
    let ask = build_lead_ask_factory(
        runtime,
        session.harness,
        &session.id,
        project_path,
        ep.lead_ask_check,
    );
    let system_prompt = match launch.lead_prompt {
        Some(prompt) => {
            Some(lead_instructions(runtime, session.harness, prompt, project_path).await)
        }
        None => None,
    };
    Ok(LaunchKind::Lead(LeadLaunch {
        ctl: ep.ctl.clone(),
        scratch: (lead::LEAD_SCRATCH_ENV.into(), scratch),
        ask,
        system_prompt,
    }))
}

async fn require_lead_version(runtime: &HyprlayerRuntime, harness: Harness) -> Result<()> {
    let status = runtime.binaries.status(agent::binary_kind(harness)).await;
    let version = status.version.as_deref().and_then(parse_semver);
    agent::check_lead_version(harness, version)
}

async fn lead_instructions(
    runtime: &HyprlayerRuntime,
    harness: Harness,
    prompt: &str,
    project_path: &str,
) -> String {
    let notes = agent::lead_support(harness)
        .prompt_notes
        .unwrap_or_default();
    let memory = lead_memory_index(runtime, project_path)
        .await
        .map_or_else(String::new, |index| {
            format!("\n## Project memory\n\nThe index of what is saved:\n\n{index}\n")
        });
    format!("{prompt}\n{notes}{memory}")
}

fn build_lead_ask_factory(
    runtime: &HyprlayerRuntime,
    harness: Harness,
    session_id: &str,
    project_path: &str,
    check: LeadAskCheck,
) -> LeadAskFactory {
    let rt = runtime.handle.clone();
    let sid = session_id.to_string();
    let project = project_path.to_string();
    Box::new(move |config| {
        Arc::new(move |tool_name, args, cwd| {
            let rt = rt.clone();
            let sid = sid.clone();
            let project = project.clone();
            let config = config.clone();
            Box::pin(async move {
                let scope = match rt.upgrade() {
                    Some(rt) => rt.agent_control().write_scope_of(&sid, &project).await.ok(),
                    None => None,
                };
                match tokio::task::spawn_blocking(move || {
                    (check)(
                        harness,
                        &config,
                        scope.as_ref(),
                        &tool_name,
                        args.as_ref(),
                        &cwd,
                    )
                })
                .await
                {
                    Ok(refusal) => refusal,
                    Err(_) => {
                        Some("The Lead's guard could not run, so it refused this tool call.".into())
                    }
                }
            })
        })
    })
}

fn build_chat_launch(
    runtime: &HyprlayerRuntime,
    session: &Session,
    posture: AgyPosture,
    report_only: bool,
    review_notes: bool,
    thoughts_roots: Vec<PathBuf>,
    chat_agent: Option<&ChatAgentSnapshot>,
) -> ChatLaunch {
    let (allowed_tools, disallowed_tools) = chat_agent
        .map(ChatAgentSnapshot::agy_tool_restrictions)
        .unwrap_or((None, Vec::new()));
    let base_prompt =
        review_notes.then(|| pipeline::review_notes_instruction(&session.workstream_id));
    let agent_prompt = chat_agent.and_then(|snap| snap.system_prompt_appendix(false));
    let ep = runtime.agent_control_endpoint.as_ref();
    ChatLaunch {
        base_posture: posture,
        report_only,
        thoughts_roots,
        ctl: ep.map(|e| e.ctl.clone()),
        shell_check: ep.map(|e| e.stage_shell_check),
        allowed_tools,
        disallowed_tools,
        rules: chat_agent
            .map(|snap| snap.rules.clone())
            .unwrap_or_default(),
        allowed_delegates: chat_agent.and_then(|snap| snap.resolved_delegates.clone()),
        denied_delegates: chat_agent
            .map(|snap| snap.denied_delegates.clone())
            .unwrap_or_default(),
        append_system_prompt: combine_prompt_sections(base_prompt, agent_prompt),
    }
}

async fn owed_stop_note(runtime: &HyprlayerRuntime, session_id: &str) -> Debt {
    let settled = runtime.session_actors.settle_arrivals(session_id).await;
    let (db, id) = (runtime.db.clone(), session_id.to_string());
    let read = blocking(move || {
        Ok(debt_after(
            db.session_turn_log(&id)?,
            db.session_stops(&id)?,
        ))
    })
    .await;
    settled.and(read).unwrap_or_else(|e| {
        tracing::warn!("session {session_id}: could not tell if a stopped turn is owed: {e}");
        Debt::Stopped
    })
}

fn session_title_callback(
    runtime: &HyprlayerRuntime,
    session: &Session,
) -> Arc<dyn Fn(String) + Send + Sync> {
    let db = runtime.db.clone();
    let events = runtime.events.clone();
    let session_id = session.id.clone();
    let workstream_id = session.workstream_id.clone();
    Arc::new(move |title: String| {
        let db = db.clone();
        let events = events.clone();
        let session_id = session_id.clone();
        let workstream_id = workstream_id.clone();
        tokio::spawn(async move {
            let written = blocking(move || {
                if !db.set_session_title_if_unset(&session_id, &title)? {
                    return Ok(None);
                }
                db.get_session(&session_id)
            })
            .await;
            if let Ok(Some(session)) = written {
                let _ = events.send(RuntimeEvent::SessionLifecycle {
                    session_id: session.id,
                    workstream_id,
                    state: session.state,
                });
            }
        });
    })
}
