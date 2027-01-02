use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode, Stage};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::agent_protections::{AgentLimitConfig, ProtectionPolicy, resolve_confined_paths};
use crate::contract::launch::{ControlLink, Conversation};
use crate::contract::rules::AgentRule;
use crate::error::{CoreError, Result};
use crate::mcp_tools::{AGENT_CTL_ENV, MCP_SERVER};
use crate::pipeline;
use crate::shell::toml_literal;

use super::driver::{AgentSandbox, CodexDriver, LeadSandbox, SpawnConfig};
use super::limits::{disable_agents, disable_subagents_args, mcp_servers as filtered_mcp_servers};
use super::protocol::{CodexPosture, CollabMode};
use super::{FILE_SIGN_IN, PriorTurns};

const MCP_TOOL_TIMEOUT_SECS: u32 = 610;
const SANDBOX_CARGO_ENV: [(&str, &str); 2] =
    [("RUSTC_WRAPPER", ""), ("RUSTC_WORKSPACE_WRAPPER", "")];

pub struct McpArgsInputs<'a> {
    pub session_id: &'a str,
    pub is_lead: bool,
    pub permission_mode: PermissionMode,
    pub codex_supports_mcp: bool,
    pub link: Option<&'a ControlLink>,
}

pub struct LeadInputs {
    pub project_path: String,
    pub home: PathBuf,
    pub scratch_env: (String, PathBuf),
    pub ctl: PathBuf,
    pub writable: Vec<PathBuf>,
}

pub struct ProtectInputs<'a> {
    pub agent_name: &'a str,
    pub cwd: &'a str,
    pub project_path: &'a str,
    pub home_dir: &'a Path,
    pub codex_home: &'a Path,
    pub isolated_home: PathBuf,
    pub add_dirs: &'a [PathBuf],
    pub base_posture: CodexPosture,
    pub permission_mode: PermissionMode,
    pub policy: &'a ProtectionPolicy,
    pub ctl: Option<&'a Path>,
    pub launch_dir: PathBuf,
}

pub struct ProtectedAgent {
    pub sandbox: AgentSandbox,
    pub env: Vec<(String, String)>,
    pub args: Vec<String>,
}

pub struct AgentInputs {
    pub limits: AgentLimitConfig,
    pub mcp_servers: Option<Map<String, Value>>,
    pub network_off: bool,
    pub protected: Option<ProtectedAgent>,
}

pub enum LaunchKind {
    Lead(LeadInputs),
    Chat(Option<AgentInputs>),
}

pub enum DeveloperInstructions {
    Lead(String),
    Chat {
        workstream_id: String,
        stage: Stage,
        memory: Option<String>,
        user_has_own_instructions: bool,
        agent_prompt: Option<String>,
    },
}

pub struct LaunchInputs {
    pub codex_bin: PathBuf,
    pub cwd: PathBuf,
    pub posture: CodexPosture,
    pub add_dirs: Vec<PathBuf>,
    pub skill_roots: Vec<PathBuf>,
    pub conversation: Conversation,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub base_env: Vec<(String, String)>,
    pub mcp_args: Vec<String>,
    pub instructions: DeveloperInstructions,
    pub kind: LaunchKind,
}

#[derive(Default)]
struct RoleParts {
    lead: Option<LeadSandbox>,
    agent_sandbox: Option<AgentSandbox>,
    env: Vec<(String, String)>,
    args: Vec<String>,
    network_off: bool,
    mcp_servers: Option<Map<String, Value>>,
    disabled_mcp_servers: Vec<String>,
    subagent_args: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexGuardPolicy<'a> {
    helper_name: &'a str,
    parent_mode: PermissionMode,
    rules: &'a [AgentRule],
    strict_mcp: bool,
    harness: Harness,
}

pub fn mcp_args(inputs: McpArgsInputs<'_>) -> Result<Vec<String>> {
    let Some(link) = inputs.link else {
        return Ok(Vec::new());
    };
    if !inputs.is_lead && !inputs.codex_supports_mcp {
        return Ok(Vec::new());
    }
    let read_only = !inputs.is_lead && inputs.permission_mode != PermissionMode::BypassPermissions;
    match codex_mcp_args(&link.ctl, &link.identity_env, read_only) {
        Some(args) => Ok(args),
        None if inputs.is_lead => Err(CoreError::LeadCodexGuard {
            detail: "the agent-control tools could not be configured".into(),
        }),
        None => {
            tracing::info!(
                "codex session {} gets no MCP server: a value cannot be a TOML literal",
                inputs.session_id
            );
            Ok(Vec::new())
        }
    }
}

pub fn protect(
    inputs: ProtectInputs<'_>,
    env_var: impl Fn(&str) -> Option<String>,
) -> Result<ProtectedAgent> {
    let env = vec![(
        "CODEX_HOME".into(),
        inputs.isolated_home.to_string_lossy().into_owned(),
    )];
    let args = trust_and_sign_in_args(inputs.cwd, inputs.project_path);
    let confined_paths = inputs
        .policy
        .confined
        .then(|| {
            resolve_confined_paths(
                Path::new(inputs.cwd),
                Path::new(inputs.project_path),
                inputs.add_dirs,
                inputs.home_dir,
                env_var,
                inputs.agent_name,
                Harness::Codex,
            )
        })
        .transpose()?;
    let (writable, readable, git_read_only, secret_deny_read) = match &confined_paths {
        Some(paths) => (
            paths.sandbox_write_roots(),
            paths.sandbox_read_roots(),
            paths.git_read_only_paths(),
            paths.secret_deny_read_paths(),
        ),
        None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
    };
    let (read_only_subpaths, deny_read) = sandbox_path_guards(
        inputs.policy.confined,
        git_read_only,
        secret_deny_read,
        inputs.isolated_home,
        inputs.codex_home,
        inputs.home_dir,
    );
    let (guard, launch_dir) = build_agent_guard(
        inputs.agent_name,
        inputs.policy,
        inputs.permission_mode,
        inputs.ctl,
        inputs.launch_dir,
    )?;
    Ok(ProtectedAgent {
        sandbox: AgentSandbox {
            agent_name: inputs.agent_name.to_string(),
            base_posture: inputs.base_posture,
            worktree: PathBuf::from(inputs.cwd),
            add_dirs: inputs.add_dirs.to_vec(),
            network_off: inputs.policy.network_off,
            confined: inputs.policy.confined,
            writable,
            readable,
            read_only_subpaths,
            deny_read,
            guard,
            launch_dir,
        },
        env,
        args,
    })
}

pub fn spawn_config(inputs: LaunchInputs) -> SpawnConfig {
    let owed_cut = inputs.conversation.owed_cut();
    let (resume, prior_turns) = match inputs.conversation {
        Conversation::GoOn {
            id: Some(id),
            rewinds,
        } => (Some(id), rewinds.kept),
        Conversation::New | Conversation::StartOver(_) | Conversation::GoOn { id: None, .. } => {
            (None, PriorTurns::default())
        }
    };
    let role = resolve_role_parts(inputs.kind);
    let cargo_env = role.network_off.then(|| {
        SANDBOX_CARGO_ENV
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
    });
    let env = inputs
        .base_env
        .into_iter()
        .chain(role.env)
        .chain(cargo_env.into_iter().flatten())
        .collect();
    let extra_args = inputs
        .mcp_args
        .into_iter()
        .chain(role.args)
        .chain(role.subagent_args)
        .collect();
    SpawnConfig {
        codex_bin: inputs.codex_bin,
        cwd: inputs.cwd,
        posture: inputs.posture,
        add_dirs: inputs.add_dirs,
        skill_roots: inputs.skill_roots,
        resume,
        prior_turns,
        owed_cut,
        model: inputs.model,
        effort: inputs.effort,
        ephemeral: false,
        env,
        developer_instructions: join_developer_instructions(inputs.instructions),
        lead: role.lead,
        agent_sandbox: role.agent_sandbox,
        mcp_servers: role.mcp_servers,
        disabled_mcp_servers: role.disabled_mcp_servers,
        extra_args,
    }
}

pub fn leave_saved_plan_mode(driver: &CodexDriver) {
    // WHY: codex 0.156+ resumes a thread in its saved plan mode, and a relaunch never runs phase two to leave it.
    if driver.observed_collab_mode().as_deref() == Some("plan") {
        driver.set_collab_mode(Some(CollabMode::Default));
    }
}

fn resolve_role_parts(kind: LaunchKind) -> RoleParts {
    match kind {
        LaunchKind::Lead(lead) => build_lead_parts(lead),
        LaunchKind::Chat(None) => RoleParts::default(),
        LaunchKind::Chat(Some(agent)) => build_chat_agent_parts(agent),
    }
}

fn build_lead_parts(lead: LeadInputs) -> RoleParts {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let (scratch_key, scratch) = lead.scratch_env;
    let env = vec![
        ("CODEX_HOME".into(), text(&lead.home)),
        (scratch_key, text(&scratch)),
        ("TMPDIR".into(), text(&scratch)),
    ];
    let args = [
        format!(
            "projects.{}.trust_level='untrusted'",
            toml::Value::String(lead.project_path.clone())
        ),
        FILE_SIGN_IN.to_string(),
    ]
    .into_iter()
    .flat_map(|pair| ["-c".to_string(), pair])
    .collect();
    RoleParts {
        lead: Some(LeadSandbox {
            guard: codex_lead_guard_command(&lead.ctl, &lead.project_path),
            writable: lead.writable,
        }),
        env,
        args,
        ..RoleParts::default()
    }
}

fn build_chat_agent_parts(agent: AgentInputs) -> RoleParts {
    let (agent_sandbox, env, args) = match agent.protected {
        Some(protected) => (Some(protected.sandbox), protected.env, protected.args),
        None => (None, Vec::new(), Vec::new()),
    };
    let unprotected = agent_sandbox.is_none();
    let mcp_servers = unprotected
        .then(|| filtered_mcp_servers(&agent.limits, agent.mcp_servers.as_ref()))
        .flatten();
    let subagent_args = match unprotected {
        true => disable_subagents_args(disable_agents(&agent.limits)),
        false => Vec::new(),
    };
    RoleParts {
        agent_sandbox,
        env,
        args,
        network_off: agent.network_off,
        mcp_servers,
        disabled_mcp_servers: agent.limits.disabled_mcp_servers,
        subagent_args,
        ..RoleParts::default()
    }
}

fn sandbox_path_guards(
    confined: bool,
    git_read_only: Vec<PathBuf>,
    secret_deny_read: Vec<PathBuf>,
    isolated_home: PathBuf,
    codex_home: &Path,
    home_dir: &Path,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let codex_homes = [isolated_home, codex_home.to_path_buf()];
    match confined {
        true => {
            let default_codex = home_dir.join(".codex");
            let extra_default = (default_codex != codex_home).then_some(default_codex);
            (
                git_read_only,
                secret_deny_read
                    .into_iter()
                    .chain(codex_homes)
                    .chain(extra_default)
                    .collect(),
            )
        }
        false => (
            git_read_only.into_iter().chain(codex_homes).collect(),
            secret_deny_read,
        ),
    }
}

fn join_developer_instructions(input: DeveloperInstructions) -> Option<String> {
    match input {
        DeveloperInstructions::Lead(instructions) => Some(instructions),
        DeveloperInstructions::Chat {
            workstream_id,
            stage,
            memory,
            user_has_own_instructions,
            agent_prompt,
        } => {
            let review_notes = (stage == Stage::Implement && !user_has_own_instructions)
                .then(|| pipeline::review_notes_instruction(&workstream_id));
            let sections: Vec<String> = [memory, review_notes, agent_prompt]
                .into_iter()
                .flatten()
                .collect();
            (!sections.is_empty()).then(|| sections.join("\n\n"))
        }
    }
}

fn trust_and_sign_in_args(cwd: &str, project_path: &str) -> Vec<String> {
    let trust_pair = |p: &str| {
        let key = toml_literal(p).unwrap_or_else(|| toml::Value::String(p.to_string()).to_string());
        format!("projects.{key}.trust_level='untrusted'")
    };
    std::iter::once(trust_pair(cwd))
        .chain((project_path != cwd).then(|| trust_pair(project_path)))
        .chain(std::iter::once(FILE_SIGN_IN.to_string()))
        .flat_map(|pair| ["-c".to_string(), pair])
        .collect()
}

fn build_agent_guard(
    agent_name: &str,
    chat_policy: &ProtectionPolicy,
    permission_mode: PermissionMode,
    ctl: Option<&Path>,
    launch_dir: PathBuf,
) -> Result<(Option<String>, Option<PathBuf>)> {
    if chat_policy.rules.is_empty() {
        return Ok((None, None));
    }
    let ctl = ctl.ok_or_else(|| CoreError::ChatAgentSandboxUnavailable {
        name: agent_name.to_string(),
        harness: Harness::Codex,
        detail: "the rule guard hook binary is unavailable".into(),
    })?;
    let guard_policy = CodexGuardPolicy {
        helper_name: agent_name,
        parent_mode: permission_mode,
        rules: &chat_policy.rules,
        strict_mcp: true,
        harness: Harness::Codex,
    };
    let policy_json = serde_json::to_string(&guard_policy)
        .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
    let policy_path = write_private_launch_file(
        &launch_dir,
        "codex-agent-guard.json",
        policy_json.as_bytes(),
    )?;
    let cmd = codex_helper_guard_command(ctl, &policy_path);
    if cfg!(windows) && toml_literal(&cmd).is_none() {
        return Err(CoreError::ChatAgentSandboxUnavailable {
            name: agent_name.to_string(),
            harness: Harness::Codex,
            detail: "the rule guard hook path could not be quoted for Codex on Windows".into(),
        });
    }
    Ok((Some(cmd), Some(launch_dir)))
}

fn mcp_env(identity_env: &[(String, String)]) -> impl Iterator<Item = &(String, String)> {
    identity_env.iter().filter(|(k, _)| k != AGENT_CTL_ENV)
}

fn codex_mcp_args(
    ctl: &Path,
    identity_env: &[(String, String)],
    read_only: bool,
) -> Option<Vec<String>> {
    let args = if read_only {
        "['mcp','--read-only']"
    } else {
        "['mcp']"
    };
    let env = mcp_env(identity_env)
        .map(|(k, v)| Some(format!("{k}={}", toml_literal(v)?)))
        .collect::<Option<Vec<_>>>()?
        .join(",");
    let key = format!("mcp_servers.{MCP_SERVER}");
    let pairs = [
        format!("{key}.command={}", toml_literal(ctl.to_str()?)?),
        format!("{key}.args={args}"),
        format!("{key}.env={{{env}}}"),
        format!("{key}.default_tools_approval_mode='approve'"),
        format!("{key}.tool_timeout_sec={MCP_TOOL_TIMEOUT_SECS}"),
    ];
    Some(
        pairs
            .into_iter()
            .flat_map(|pair| ["-c".to_string(), pair])
            .collect(),
    )
}

fn codex_shell_quote(s: &str) -> String {
    #[cfg(windows)]
    {
        format!("'{}'", s.replace('\'', "''"))
    }
    #[cfg(not(windows))]
    {
        crate::process::sh_quote(s)
    }
}

fn codex_invoke(ctl: &str) -> String {
    #[cfg(windows)]
    {
        format!("& {}", codex_shell_quote(ctl))
    }
    #[cfg(not(windows))]
    {
        codex_shell_quote(ctl)
    }
}

fn codex_lead_guard_command(ctl: &Path, checkout: &str) -> String {
    format!(
        "{} lead-guard {} --codex",
        codex_invoke(&ctl.to_string_lossy()),
        codex_shell_quote(checkout)
    )
}

fn codex_helper_guard_command(ctl: &Path, policy_path: &Path) -> String {
    format!(
        "{} helper-guard {} --codex",
        codex_invoke(&ctl.to_string_lossy()),
        codex_shell_quote(&policy_path.to_string_lossy())
    )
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
