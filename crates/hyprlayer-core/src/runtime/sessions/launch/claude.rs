use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_models::{PermissionMode, SessionEvent};

use crate::agent::{self, AgentDriver, Conversation, Harness, Started};
use crate::agent_helpers::{
    HelperGuardPolicy, HelperResolveInput, ResolvedHelper, ResolvedHelpers,
};
use crate::agent_protections::{
    ProtectionPolicy, check_claude_sandbox_settings, resolve_confined_paths,
};
use crate::capability::ClaudePolicy;
use crate::chat_agent::ChatAgentSnapshot;
use crate::claude::driver::{self as claude_driver, Leftover};
use crate::claude::history::{self, Aside, Start};
use crate::claude::{ClaudeDriver, SpawnConfig};
use crate::error::{CoreError, Result};
use crate::lead;
use crate::pipeline::{self, SessionAgent};
use crate::process::binaries::{BinaryKind, parse_semver};
use crate::runtime::HyprlayerRuntime;
use crate::runtime::agent_control::inject;
use crate::runtime::agent_control::lead_sandbox::SANDBOX_CARGO_ENV;
use crate::settings::{AgentLibrarySettings, ClaudeSettings};
use crate::store::{Rewinds, Session};

use super::super::service::blocking;
use super::{Launcher, combine_prompt_sections};

const RESUME_WAIT_ENV: &str = "HYPRLAYER_CLAUDE_RESUME_WAIT_MS";

#[derive(Default)]
struct ClaudeChatConfig {
    tools: Option<Vec<String>>,
    hooks: Option<serde_json::Value>,
    guard_policy: Option<HelperGuardPolicy>,
    extra_settings: Option<serde_json::Map<String, serde_json::Value>>,
    strict_mcp_config: bool,
    prompt: Option<String>,
}

struct CheckedLimits {
    allowed_tools: Vec<String>,
    disallowed_tools: Vec<String>,
    mcp_config: Option<String>,
    chat: ClaudeChatConfig,
}

struct TakeUp {
    resume: Option<String>,
    resume_at: Option<String>,
    rewound: bool,
    aside: Option<Aside>,
}

struct BuiltInputs {
    claude: PathBuf,
    permission_mode: PermissionMode,
    review_notes: bool,
    agent: Option<SessionAgent>,
    checked: CheckedLimits,
    helper_agents: Vec<ResolvedHelper>,
    helper_ctl: Option<PathBuf>,
    add_dirs: Vec<PathBuf>,
    env: Vec<(String, String)>,
    chrome: bool,
    claude_version: Option<[u64; 3]>,
}

pub(super) async fn start(launch: Launcher<'_>, policy: ClaudePolicy) -> Result<Started> {
    let runtime = launch.runtime();
    let session = launch.session();
    let permission_mode = policy.permission_mode;
    let built = prepare_inputs(&launch, policy).await?;
    let taken = take_up(
        launch.sessions,
        session,
        launch.params.resume,
        launch.conversation,
    )
    .await?;
    let config = spawn_config(
        runtime,
        launch.params,
        launch.link.as_ref(),
        built,
        taken.resume,
        taken.resume_at,
        taken.rewound,
    );
    spawn_and_verify_resume(runtime, session, permission_mode, config, taken.aside).await
}

async fn prepare_inputs(launch: &Launcher<'_>, policy: ClaudePolicy) -> Result<BuiltInputs> {
    let runtime = launch.runtime();
    let session = launch.session();
    let project_path = launch.project_path();
    let claude = runtime.binaries.require(BinaryKind::Claude).await?;
    let claude_version = claude_version(runtime).await;
    let chat_policy = launch
        .chat_agent
        .map(ChatAgentSnapshot::protection_policy)
        .unwrap_or_default();
    check_preflight(runtime, session, &chat_policy, claude_version)?;

    let mut add_dirs = launch.sessions.thoughts_add_dirs(project_path).await?;
    let settings = runtime.settings.get().await;
    let ClaudePolicy {
        permission_mode,
        allowed_tools,
        disallowed_tools,
        agent,
        review_notes,
    } = policy;
    let agent = resolve_agent(runtime, launch, agent);
    let helper_ctl = runtime
        .agent_control_endpoint
        .as_ref()
        .map(|ep| ep.ctl.clone());
    let resolved_helpers = resolve_helpers(
        launch,
        HelperInputs {
            library: &settings.agents,
            chat_policy: &chat_policy,
            permission_mode,
            thoughts_dirs: &add_dirs,
            reserved_name: agent.as_ref().map(|a| a.name),
            helper_ctl: helper_ctl.as_deref(),
            claude_version,
        },
    )
    .await;
    for warning in &resolved_helpers.warnings {
        tracing::warn!("session {}: {warning}", session.id);
    }
    let checked = prepare_tools_and_limits(
        launch,
        LimitsInputs {
            permission_mode,
            allowed_tools,
            disallowed_tools,
            chat_policy: &chat_policy,
            thoughts_dirs: &add_dirs,
            helper_disallowed_tools: resolved_helpers.disallowed_tools,
            helper_ctl: helper_ctl.as_deref(),
        },
    )?;
    let mut env = build_env(
        runtime,
        &settings.providers.claude,
        launch.identity_env(),
        chat_policy.network_off,
    )
    .await;
    if session.lead {
        let scratch = runtime
            .agent_control()
            .write_scope_of(&session.id, project_path)
            .await?
            .scratch;
        env.push((
            lead::LEAD_SCRATCH_ENV.into(),
            scratch.to_string_lossy().into_owned(),
        ));
        add_dirs.push(scratch);
    }
    Ok(BuiltInputs {
        claude,
        permission_mode,
        review_notes,
        agent,
        checked,
        helper_agents: resolved_helpers.entries,
        helper_ctl,
        add_dirs,
        env,
        chrome: settings.providers.claude.chrome_enabled,
        claude_version,
    })
}

fn check_preflight(
    runtime: &HyprlayerRuntime,
    session: &Session,
    chat_policy: &ProtectionPolicy,
    claude_version: Option<[u64; 3]>,
) -> Result<()> {
    if session.lead || !chat_policy.is_empty() {
        check_hook_failure_version(session.harness, session.lead, claude_version)?;
    }
    if chat_policy.has_sandbox() {
        check_claude_sandbox_settings(
            &runtime.paths.claude_config_dir,
            Path::new(&session.cwd),
            chat_policy,
        )?;
    }
    Ok(())
}

fn check_hook_failure_version(
    harness: Harness,
    session_lead: bool,
    found: Option<[u64; 3]>,
) -> Result<()> {
    if session_lead {
        return agent::check_lead_version(harness, found);
    }
    let Some(min) = agent::lead_support(harness).min_version else {
        return Ok(());
    };
    if found.is_some_and(|version| version >= min) {
        return Ok(());
    }
    let dotted = |[major, minor, patch]: [u64; 3]| format!("{major}.{minor}.{patch}");
    Err(CoreError::BinaryTooOld {
        name: harness.as_str().into(),
        found: found.map_or_else(|| "unknown".into(), dotted),
        min: dotted(min),
    })
}

fn resolve_agent(
    runtime: &HyprlayerRuntime,
    launch: &Launcher<'_>,
    policy_agent: Option<SessionAgent>,
) -> Option<SessionAgent> {
    match launch.lead_prompt {
        Some(prompt) => {
            let mut lead_agent = lead::agent(prompt.to_string());
            lead_agent.hooks = runtime
                .agent_control_endpoint
                .as_ref()
                .map(|endpoint| inject::lead_guard_hooks(&endpoint.ctl, launch.project_path()));
            Some(lead_agent)
        }
        None => policy_agent,
    }
}

struct HelperInputs<'a> {
    library: &'a AgentLibrarySettings,
    chat_policy: &'a ProtectionPolicy,
    permission_mode: PermissionMode,
    thoughts_dirs: &'a [PathBuf],
    reserved_name: Option<&'static str>,
    helper_ctl: Option<&'a Path>,
    claude_version: Option<[u64; 3]>,
}

async fn resolve_helpers(launch: &Launcher<'_>, inputs: HelperInputs<'_>) -> ResolvedHelpers {
    let runtime = launch.runtime();
    let store_root = runtime
        .paths
        .hyprlayer_config_file
        .parent()
        .map(|dir| dir.join("agents"));
    let worktree_path = PathBuf::from(&launch.session().cwd);
    let project_root = PathBuf::from(launch.project_path());
    let home_dir = runtime.environment.home_dir.clone();
    let prompt_vars = resolve_helper_prompt_vars(
        launch,
        &worktree_path,
        &project_root,
        &home_dir,
        store_root.as_deref(),
        inputs.library,
    )
    .await;
    let skill_home = runtime.skills().skill_home();
    let lib = inputs.library.clone();
    let ctl = inputs.helper_ctl.map(Path::to_path_buf);
    let parent_protections = (!inputs.chat_policy.is_empty()).then(|| inputs.chat_policy.clone());
    let thoughts = inputs.thoughts_dirs.to_vec();
    let permission_mode = inputs.permission_mode;
    let reserved_name = inputs.reserved_name;
    let claude_version = inputs.claude_version;
    blocking(move || {
        Ok(crate::agent_helpers::resolve_claude_helpers(
            &HelperResolveInput {
                worktree: &worktree_path,
                project_root: &project_root,
                home: &home_dir,
                skill_home: &skill_home,
                store_root: store_root.as_deref(),
                library: &lib,
                parent_mode: permission_mode,
                parent_protections: parent_protections.as_ref(),
                thoughts_dirs: &thoughts,
                prompt_vars: &prompt_vars,
                reserved_agent_name: reserved_name,
                ctl: ctl.as_deref(),
                claude_version,
            },
        ))
    })
    .await
    .unwrap_or_default()
}

async fn resolve_helper_prompt_vars(
    launch: &Launcher<'_>,
    worktree_path: &Path,
    project_root: &Path,
    home_dir: &Path,
    store_root: Option<&Path>,
    library: &AgentLibrarySettings,
) -> pipeline::PromptVars {
    let wt = worktree_path.to_path_buf();
    let pr = project_root.to_path_buf();
    let home = home_dir.to_path_buf();
    let store = store_root.map(Path::to_path_buf);
    let lib = library.clone();
    let need_git = blocking(move || {
        Ok(crate::agent_helpers::needed_git_vars(
            &wt,
            &pr,
            &home,
            store.as_deref(),
            &lib,
        ))
    })
    .await
    .unwrap_or_default();
    let git_vars = if need_git.any() {
        let wt = worktree_path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            crate::gitops::prompt_git_vars(
                &wt,
                need_git.changed_files,
                need_git.diff,
                need_git.last_commit,
            )
        })
        .await
        .unwrap_or_default()
    } else {
        Default::default()
    };
    pipeline::PromptVars {
        branch: launch.workstream.branch.clone(),
        base_branch: launch
            .workstream
            .base_branch
            .trim_prefix("origin/")
            .to_string(),
        changed_files: git_vars.changed_files,
        diff: git_vars.diff,
        last_commit: git_vars.last_commit,
    }
}

struct LimitsInputs<'a> {
    permission_mode: PermissionMode,
    allowed_tools: Vec<String>,
    disallowed_tools: Vec<String>,
    chat_policy: &'a ProtectionPolicy,
    thoughts_dirs: &'a [PathBuf],
    helper_disallowed_tools: Vec<String>,
    helper_ctl: Option<&'a Path>,
}

fn prepare_tools_and_limits(
    launch: &Launcher<'_>,
    inputs: LimitsInputs<'_>,
) -> Result<CheckedLimits> {
    let LimitsInputs {
        permission_mode,
        mut allowed_tools,
        mut disallowed_tools,
        chat_policy,
        thoughts_dirs,
        helper_disallowed_tools,
        helper_ctl,
    } = inputs;
    let runtime = launch.runtime();
    let session = launch.session();
    let worktree_path = PathBuf::from(&session.cwd);
    disallowed_tools.extend(helper_disallowed_tools);
    // WHY: the app owns goals, so Claude sessions cannot propose native goals.
    disallowed_tools.push("ProposeGoal".into());
    if !launch.params.report_only {
        allowed_tools.extend(pipeline::thoughts_edit_rules(session.stage, thoughts_dirs));
    }
    allowed_tools.extend(launch.params.extra_allowed_tools.iter().cloned());
    disallowed_tools.extend(launch.params.extra_disallowed_tools.iter().cloned());
    let mut mcp_config = launch.link.as_ref().map(|link| {
        allowed_tools.extend(inject::mcp_allow_rules());
        inject::claude_mcp_config(&link.ctl, &link.identity_env).to_string()
    });
    let confined_paths = match (chat_policy.confined, launch.chat_agent) {
        (true, Some(snap)) => Some(resolve_confined_paths(
            &worktree_path,
            Path::new(launch.project_path()),
            thoughts_dirs,
            &runtime.environment.home_dir,
            |k| {
                runtime
                    .environment
                    .var(k)
                    .map(|v| v.to_string_lossy().into_owned())
            },
            &snap.name,
            Harness::Claude,
        )?),
        _ => None,
    };
    let chat = match launch.chat_agent {
        Some(snap) => {
            allowed_tools.extend(snap.claude_mcp_allowed_tools());
            disallowed_tools.extend(snap.claude_extra_disallowed_tools());
            if let Some(merged) = snap.claude_merged_mcp_config(mcp_config.as_deref()) {
                mcp_config = Some(merged);
            }
            let guard_policy = snap.claude_guard_policy(
                permission_mode,
                confined_paths.as_ref(),
                &runtime.paths.claude_config_dir,
                &worktree_path,
            );
            if !chat_policy.is_empty() && guard_policy.is_some() && helper_ctl.is_none() {
                return Err(CoreError::ChatAgentSandboxUnavailable {
                    name: snap.name.clone(),
                    harness: Harness::Claude,
                    detail: "the guard hook binary is unavailable".into(),
                });
            }
            ClaudeChatConfig {
                tools: snap.claude_tools_flag(),
                hooks: snap.hooks.clone(),
                guard_policy,
                extra_settings: snap.claude_sandbox_settings(
                    confined_paths.as_ref(),
                    &runtime.paths.claude_config_dir,
                    &worktree_path,
                ),
                strict_mcp_config: !chat_policy.is_empty(),
                prompt: snap.system_prompt_appendix(true),
            }
        }
        None => ClaudeChatConfig::default(),
    };
    Ok(CheckedLimits {
        allowed_tools,
        disallowed_tools,
        mcp_config,
        chat,
    })
}

async fn build_env(
    runtime: &HyprlayerRuntime,
    claude_cfg: &ClaudeSettings,
    identity_env: &[(String, String)],
    network_off: bool,
) -> Vec<(String, String)> {
    let path = runtime.binaries.augmented_path().await;
    let cargo_env = network_off
        .then_some(SANDBOX_CARGO_ENV)
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.to_string(), v.to_string()));
    std::iter::once(("PATH".to_string(), path.to_string_lossy().into_owned()))
        .chain(crate::runtime::providers::claude_auth_env(claude_cfg))
        .chain(runtime.environment.overlay_env())
        .chain(identity_env.iter().cloned())
        .chain(cargo_env)
        .collect()
}

async fn take_up(
    sessions: &super::super::service::SessionService<'_>,
    session: &Session,
    resume: bool,
    conversation: Conversation,
) -> Result<TakeUp> {
    let runtime = sessions.runtime;
    // WHY: claude refuses `--session-id` for an id that has a file, and `--resume` for a file
    // with no whole message in it.
    let known = match sessions.leftover(session).await {
        Leftover::Read => true,
        Leftover::None => session.provider_session_id.is_some(),
        Leftover::Unread(file) => {
            history::set_aside(&file, "unread")?;
            false
        }
    };
    let start = match conversation {
        Conversation::New => Start::Whole { agrees: true },
        Conversation::StartOver(rewinds) | Conversation::GoOn { rewinds, .. } => {
            claude_start(runtime, session, rewinds).await
        }
    };
    let aside = match start {
        Start::Fresh => Some(history::set_all_aside(
            &session.id,
            &runtime.paths.claude_config_dir,
            Path::new(&session.cwd),
        )?),
        _ => None,
    };
    let (known, resume_at, rewound) = match start {
        Start::Whole { agrees } => (known, None, agrees),
        Start::At(row) => (true, Some(row), true),
        Start::Fresh => (false, None, true),
    };
    Ok(TakeUp {
        resume: (resume && known).then(|| session.id.clone()),
        resume_at,
        rewound,
        aside,
    })
}

fn spawn_config(
    runtime: &HyprlayerRuntime,
    params: &super::super::service::LaunchSessionParams,
    link: Option<&crate::agent::ControlLink>,
    built: BuiltInputs,
    resume: Option<String>,
    resume_at: Option<String>,
    rewound: bool,
) -> SpawnConfig {
    let session = &params.session;
    let base_prompt = built
        .review_notes
        .then(|| pipeline::review_notes_instruction(&session.workstream_id));
    SpawnConfig {
        claude_bin: built.claude,
        cwd: PathBuf::from(&session.cwd),
        session_id: session.id.clone(),
        permission_mode: built.permission_mode,
        allowed_tools: built.checked.allowed_tools,
        disallowed_tools: built.checked.disallowed_tools,
        tools: built.checked.chat.tools,
        chat_hooks: built.checked.chat.hooks,
        chat_guard_policy: built.checked.chat.guard_policy,
        extra_settings: built.checked.chat.extra_settings,
        strict_mcp_config: built.checked.chat.strict_mcp_config,
        add_dirs: built.add_dirs,
        resume,
        resume_at,
        rewound,
        fork: false,
        max_budget_usd: params.max_budget_usd,
        model: params.model.clone(),
        effort: params.effort.clone(),
        chrome: built.chrome,
        auto_compact_window: session.lead.then_some(lead::CLAUDE_AUTO_COMPACT_WINDOW),
        agent: built.agent,
        helper_agents: built.helper_agents,
        helper_ctl: built.helper_ctl,
        append_system_prompt: combine_prompt_sections(base_prompt, built.checked.chat.prompt),
        fresh_system_prompt: session.lead,
        env: built.env,
        claude_config_dir: Some(runtime.paths.claude_config_dir.clone()),
        claude_managed_settings_files: runtime.paths.claude_managed_settings_files.clone(),
        home_dir: Some(runtime.environment.home_dir.clone()),
        mcp_config: built.checked.mcp_config,
        has_hyprlayer_mcp: link.is_some(),
        plugin_dir: link.and_then(|link| link.plugin_dir.clone()),
        launch_dir: runtime.pty_agents.chat_launch_dir(),
        claude_version: built.claude_version,
    }
}

async fn spawn_and_verify_resume(
    runtime: &HyprlayerRuntime,
    session: &Session,
    permission_mode: PermissionMode,
    config: SpawnConfig,
    aside: Option<Aside>,
) -> Result<Started> {
    let whole = config.resume_at.is_some().then(|| config.clone());
    let (mut driver, mut rx) = match ClaudeDriver::spawn(config) {
        Ok(spawned) => spawned,
        Err(e) => {
            aside.into_iter().for_each(Aside::put_back);
            return Err(e);
        }
    };
    if let Some(whole) = whole
        && !driver
            .took_resume_point(permission_mode, resume_wait(runtime))
            .await?
    {
        let told = SessionEvent::ProtocolError {
            detail: "Claude could not drop the removed turns, so it still remembers them".into(),
            raw: driver.stderr_tail(),
        };
        runtime.session_actors.log(&session.id, told).await;
        (driver, rx) = ClaudeDriver::spawn(SpawnConfig {
            resume_at: None,
            rewound: false,
            launch_dir: runtime.pty_agents.chat_launch_dir(),
            ..whole
        })?;
    }
    Ok(Started {
        driver: Arc::new(driver) as Arc<dyn AgentDriver>,
        events: rx,
        mode: Some(permission_mode),
        watch: None,
    })
}

async fn claude_version(runtime: &HyprlayerRuntime) -> Option<[u64; 3]> {
    let status = runtime.binaries.status(BinaryKind::Claude).await;
    status.version.as_deref().and_then(parse_semver)
}

async fn claude_start(runtime: &HyprlayerRuntime, session: &Session, rewinds: Rewinds) -> Start {
    let config = runtime.paths.claude_config_dir.clone();
    let (id, cwd) = (session.id.clone(), PathBuf::from(&session.cwd));
    tokio::task::spawn_blocking(move || claude_driver::start(&id, &config, &cwd, &rewinds))
        .await
        .unwrap_or(Start::Whole { agrees: false })
}

fn resume_wait(runtime: &HyprlayerRuntime) -> Duration {
    (runtime.environment.var(RESUME_WAIT_ENV))
        .and_then(|wait| wait.to_str()?.parse().ok())
        .filter(|&ms| ms > 0)
        .map_or(claude_driver::RESUME_WAIT, Duration::from_millis)
}
