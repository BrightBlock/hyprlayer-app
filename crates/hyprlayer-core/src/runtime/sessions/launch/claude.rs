use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_models::PermissionMode;

use crate::agent::Started;
use crate::agent_helpers::{HelperResolveInput, ResolvedHelpers};
use crate::agent_protections::ProtectionPolicy;
use crate::capability::ClaudePolicy;
use crate::chat_agent::ChatAgentSnapshot;
use crate::claude::driver as claude_driver;
use crate::claude::helpers::ResolvedHelper;
use crate::claude::launch::{
    self as claude_launch, ChatAgentInputs, CheckedLimits, LaunchInputs, LimitInputs,
    PreflightInputs, Retry, TranscriptAt,
};
use crate::contract::launch::SANDBOX_CARGO_ENV;
use crate::error::Result;
use crate::lead;
use crate::pipeline::{self, SessionAgent};
use crate::process::binaries::{BinaryKind, parse_semver};
use crate::runtime::HyprlayerRuntime;
use crate::settings::{AgentLibrarySettings, ClaudeSettings};

use super::super::service::blocking;
use super::Launcher;

const RESUME_WAIT_ENV: &str = "HYPRLAYER_CLAUDE_RESUME_WAIT_MS";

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
    let built = prepare_inputs(&launch, policy).await?;
    let at = TranscriptAt {
        session_id: session.id.clone(),
        claude_config_dir: runtime.paths.claude_config_dir.clone(),
        cwd: PathBuf::from(&session.cwd),
        has_provider_session_id: session.provider_session_id.is_some(),
    };
    let has_hyprlayer_mcp = launch.link.is_some();
    let plugin_dir = launch.plugin_dir().map(Path::to_path_buf);
    let conversation = launch.conversation;
    let taken = blocking(move || claude_launch::take_up(&conversation, &at)).await?;
    let config = claude_launch::spawn_config(LaunchInputs {
        claude_bin: built.claude,
        cwd: PathBuf::from(&session.cwd),
        session_id: session.id.clone(),
        workstream_id: session.workstream_id.clone(),
        lead: session.lead,
        permission_mode: built.permission_mode,
        review_notes: built.review_notes,
        agent: built.agent,
        checked: built.checked,
        helper_agents: built.helper_agents,
        helper_ctl: built.helper_ctl,
        add_dirs: built.add_dirs,
        resume: taken.resume,
        resume_at: taken.resume_at,
        rewound: taken.rewound,
        max_budget_usd: launch.params.max_budget_usd,
        model: launch.params.model.clone(),
        effort: launch.params.effort.clone(),
        chrome: built.chrome,
        env: built.env,
        claude_config_dir: runtime.paths.claude_config_dir.clone(),
        claude_managed_settings_files: runtime.paths.claude_managed_settings_files.clone(),
        home_dir: runtime.environment.home_dir.clone(),
        has_hyprlayer_mcp,
        plugin_dir,
        launch_dir: runtime.pty_agents.chat_launch_dir(),
        claude_version: built.claude_version,
    });
    let retry = Retry {
        resume_wait: resume_wait(runtime),
        launch_dir: runtime.pty_agents.chat_launch_dir(),
    };
    claude_launch::start(config, taken.aside, retry, async |event| {
        runtime.session_actors.log(&session.id, event).await;
    })
    .await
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
    claude_launch::preflight(PreflightInputs {
        lead: session.lead,
        chat_policy: &chat_policy,
        claude_version,
        claude_config_dir: &runtime.paths.claude_config_dir,
        cwd: Path::new(&session.cwd),
    })?;

    let thoughts_dirs = launch.sessions.thoughts_add_dirs(project_path).await?;
    let settings = runtime.settings.get().await;
    let ClaudePolicy {
        permission_mode,
        allowed_tools,
        disallowed_tools,
        agent,
        review_notes,
    } = policy;
    let helper_ctl = runtime
        .agent_control_endpoint
        .as_ref()
        .map(|ep| ep.ctl.clone());
    let lead_agent = launch.lead_prompt.map(|p| lead::agent(p.to_string()));
    let agent =
        claude_launch::resolve_agent(lead_agent, agent, helper_ctl.as_deref(), project_path);
    let resolved_helpers = resolve_helpers(
        launch,
        HelperInputs {
            library: &settings.agents,
            chat_policy: &chat_policy,
            permission_mode,
            thoughts_dirs: &thoughts_dirs,
            reserved_name: agent.as_ref().map(|a| a.name),
            helper_ctl: helper_ctl.as_deref(),
            claude_version,
        },
    )
    .await;
    for warning in &resolved_helpers.warnings {
        tracing::warn!("session {}: {warning}", session.id);
    }
    let checked = check_limits(
        launch,
        LimitsContext {
            permission_mode,
            policy_allowed_tools: allowed_tools,
            policy_disallowed_tools: disallowed_tools,
            helper_disallowed_tools: resolved_helpers.disallowed_tools,
            thoughts_dirs: &thoughts_dirs,
            helper_ctl: helper_ctl.as_deref(),
            chat_policy: &chat_policy,
        },
    )?;
    let (env, add_dirs) = build_env_and_dirs(
        launch,
        &settings.providers.claude,
        chat_policy.network_off,
        thoughts_dirs,
    )
    .await?;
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

struct LimitsContext<'a> {
    permission_mode: PermissionMode,
    policy_allowed_tools: Vec<String>,
    policy_disallowed_tools: Vec<String>,
    helper_disallowed_tools: Vec<String>,
    thoughts_dirs: &'a [PathBuf],
    helper_ctl: Option<&'a Path>,
    chat_policy: &'a ProtectionPolicy,
}

fn check_limits(launch: &Launcher<'_>, ctx: LimitsContext<'_>) -> Result<CheckedLimits> {
    let runtime = launch.runtime();
    let session = launch.session();
    let env_var = |key: &str| {
        runtime
            .environment
            .var(key)
            .map(|v| v.to_string_lossy().into_owned())
    };
    claude_launch::limits(LimitInputs {
        stage: session.stage,
        permission_mode: ctx.permission_mode,
        report_only: launch.params.report_only,
        policy_allowed_tools: ctx.policy_allowed_tools,
        policy_disallowed_tools: ctx.policy_disallowed_tools,
        extra_allowed_tools: &launch.params.extra_allowed_tools,
        extra_disallowed_tools: &launch.params.extra_disallowed_tools,
        helper_disallowed_tools: ctx.helper_disallowed_tools,
        thoughts_dirs: ctx.thoughts_dirs,
        link: launch.link.as_ref(),
        helper_ctl: ctx.helper_ctl,
        chat_agent: launch
            .chat_agent
            .map(|snap| chat_agent_inputs(snap, ctx.chat_policy)),
        cwd: Path::new(&session.cwd),
        project_root: Path::new(launch.project_path()),
        home_dir: &runtime.environment.home_dir,
        claude_config_dir: &runtime.paths.claude_config_dir,
        env_var: &env_var,
    })
}

async fn build_env_and_dirs(
    launch: &Launcher<'_>,
    claude_cfg: &ClaudeSettings,
    network_off: bool,
    thoughts_dirs: Vec<PathBuf>,
) -> Result<(Vec<(String, String)>, Vec<PathBuf>)> {
    let runtime = launch.runtime();
    let session = launch.session();
    let base_env = build_env(runtime, claude_cfg, launch.identity_env(), network_off).await;
    let lead_scratch = match session.lead {
        true => Some(
            runtime
                .agent_control()
                .write_scope_of(&session.id, launch.project_path())
                .await?
                .scratch,
        ),
        false => None,
    };
    let env = base_env
        .into_iter()
        .chain(lead_scratch.as_ref().map(|scratch| {
            (
                lead::LEAD_SCRATCH_ENV.into(),
                scratch.to_string_lossy().into_owned(),
            )
        }))
        .collect();
    let add_dirs = thoughts_dirs.into_iter().chain(lead_scratch).collect();
    Ok((env, add_dirs))
}

fn chat_agent_inputs<'a>(
    snap: &'a ChatAgentSnapshot,
    policy: &'a ProtectionPolicy,
) -> ChatAgentInputs<'a> {
    ChatAgentInputs {
        limits: snap.limit_config(),
        claude_name: snap.claude_name(),
        policy,
        denied_skills: &snap.denied_skills,
        denied_delegates: &snap.denied_delegates,
        mcp_servers: snap.mcp_servers.as_ref(),
        hooks: snap.hooks.clone(),
        system_prompt_appendix: snap.system_prompt_appendix(true),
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
        // WHY: a daemonized server has no SSH_AUTH_SOCK of its own; without this an agent's
        // `git push` fails where a terminal's works (ADR-0009 §7).
        .chain(runtime.environment.overlay_env())
        .chain(identity_env.iter().cloned())
        .chain(cargo_env)
        .collect()
}

async fn claude_version(runtime: &HyprlayerRuntime) -> Option<[u64; 3]> {
    let status = runtime.binaries.status(BinaryKind::Claude).await;
    status.version.as_deref().and_then(parse_semver)
}

fn resume_wait(runtime: &HyprlayerRuntime) -> Duration {
    (runtime.environment.var(RESUME_WAIT_ENV))
        .and_then(|wait| wait.to_str()?.parse().ok())
        .filter(|&ms| ms > 0)
        .map_or(claude_driver::RESUME_WAIT, Duration::from_millis)
}
