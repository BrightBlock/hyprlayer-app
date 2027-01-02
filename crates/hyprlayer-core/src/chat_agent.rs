use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use hyprlayer_models::{AgentProtectionKind, Harness, PermissionMode, SessionAgentHelpers};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::agent::push_unique;
use crate::agent_helpers::{
    NeededGitVars, delegate_matches, expand_helper_prompt, load_context_appendix,
    read_agent_file_safe,
};
use crate::agent_protections::{
    AgentLimitConfig, ProtectionPolicy, WorkshopCapabilities, check_agent_limits_for_mode,
    weaker_protection_reason,
};
use crate::agents::{
    self, AgentFile, AgentOverlay, AgentRule, canonical_claude_model, claude_agent_name,
    effective_effort, effective_permission_mode, list_claude_agents, overlay_lookup_keys,
    parse_frontmatter_json, resolve_overlay,
};
use crate::error::{CoreError, Result};
use crate::pipeline::PromptVars;
use crate::process::Exec;
use crate::settings::AgentLibrarySettings;
use crate::skills::{self, SkillHome};

const MAX_PRELOADED_SKILL_BYTES: usize = 64 * 1024;
const MAX_PRELOADED_SKILLS_TOTAL_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreloadedSkill {
    pub name: String,
    pub body: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatAgentSnapshot {
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default)]
    pub file_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<Harness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_model: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub harness_models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tools_explicit: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disallowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_mcp_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_mcp_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restrict_skills: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegates: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_delegates: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_delegates: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_skills: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expanded_prompt: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub context_appendix: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preloaded_skills: Vec<PreloadedSkill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_default_model: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outside_worktree: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AgentRule>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_network: bool,
}

// WHY: mcpServers and hooks can hold credentials or env secrets, so Debug redacts their contents.
impl fmt::Debug for ChatAgentSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatAgentSnapshot")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("source", &self.source)
            .field("harness", &self.harness)
            .field("permission_mode", &self.permission_mode)
            .field("tools_explicit", &self.tools_explicit)
            .field(
                "mcp_servers_count",
                &self.mcp_servers.as_ref().map(Map::len),
            )
            .field("has_hooks", &self.hooks.is_some())
            .finish_non_exhaustive()
    }
}

pub struct ChatAgentResolveInput<'a> {
    pub agent_key: &'a str,
    pub worktree: &'a Path,
    pub project_root: &'a Path,
    pub home: &'a Path,
    pub skill_home: &'a SkillHome,
    pub store_root: Option<&'a Path>,
    pub library: &'a AgentLibrarySettings,
    pub prompt_vars: &'a PromptVars,
    pub allow_network: bool,
}

impl ChatAgentSnapshot {
    pub fn claude_name(&self) -> String {
        if self.source == "plugin"
            && let Some(plugin) = self.plugin.as_deref().filter(|p| !p.is_empty())
        {
            format!("{plugin}:{}", self.name)
        } else {
            self.name.clone()
        }
    }

    pub fn validate(&self) -> bool {
        !self.key.trim().is_empty() && !self.name.trim().is_empty()
    }

    pub fn protection_policy(&self) -> ProtectionPolicy {
        ProtectionPolicy {
            network_off: self.network == Some(false) && !self.allow_network,
            confined: self.outside_worktree == Some(false),
            rules: self.rules.clone(),
        }
    }

    pub fn has_active_protections(&self) -> bool {
        !self.protection_policy().is_empty()
    }

    pub fn has_agent_tool(&self) -> bool {
        agent_has_agent_tool(&self.tools, self.tools_explicit, &self.disallowed_tools)
    }

    pub fn workshop_capabilities(&self) -> WorkshopCapabilities {
        WorkshopCapabilities {
            restrict_skills: self.restrict_skills,
            has_delegates: !self.delegates.is_empty(),
            has_agent_tool: self.has_agent_tool(),
        }
    }

    pub fn limit_config(&self) -> AgentLimitConfig {
        AgentLimitConfig {
            name: self.name.clone(),
            tools: self.tools.clone(),
            tools_explicit: self.tools_explicit,
            disallowed_tools: self.disallowed_tools.clone(),
            disabled_mcp_servers: self.disabled_mcp_servers.clone(),
            known_mcp_servers: self.known_mcp_servers.clone(),
            restrict_skills: self.restrict_skills,
            skills: self.skills.clone(),
            has_agent_tool: self.has_agent_tool(),
            resolved_delegates: self.resolved_delegates.clone(),
            rules: self.rules.clone(),
        }
    }

    pub fn session_helpers(&self) -> SessionAgentHelpers {
        let mut denied_agents = self.denied_delegates.clone();
        push_unique(&mut denied_agents, self.claude_name());
        for rule in &self.disallowed_tools {
            if let Some(name) = rule
                .strip_prefix("Agent(")
                .and_then(|rest| rest.strip_suffix(')'))
                .map(str::trim)
                .filter(|n| !n.is_empty())
            {
                push_unique(&mut denied_agents, name.to_string());
            }
        }
        SessionAgentHelpers {
            agent_tool: self.has_agent_tool(),
            allowed_delegates: self.resolved_delegates.clone(),
            denied_agents,
        }
    }

    pub fn model_for(&self, harness: Harness) -> Option<String> {
        match harness {
            Harness::Claude => self.claude_model.clone().filter(|m| !m.is_empty()),
            other => self
                .harness_models
                .get(other.as_str())
                .cloned()
                .filter(|m| !m.is_empty()),
        }
    }

    pub fn effort_for(&self, harness: Harness, model: Option<&str>) -> Option<String> {
        normalize_effort(self.effort.as_deref()?, harness, model)
    }

    pub fn permission_mode_for(&self, harness: Harness) -> Option<PermissionMode> {
        self.permission_mode.filter(|m| harness.takes_mode(*m))
    }

    pub fn system_prompt_appendix(&self, include_skills: bool) -> Option<String> {
        let mut parts = Vec::new();
        let prompt = self.expanded_prompt.trim();
        if !prompt.is_empty() {
            parts.push(prompt.to_string());
        }
        let ctx = self.context_appendix.trim();
        if !ctx.is_empty() {
            parts.push(ctx.to_string());
        }
        if include_skills {
            for skill in &self.preloaded_skills {
                let body = skill.body.trim();
                if !body.is_empty() {
                    parts.push(format!("---\n<!-- skill: {} -->\n{body}", skill.name));
                }
            }
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    pub fn codex_disable_agents(&self) -> bool {
        !self.has_agent_tool()
    }

    pub fn codex_mcp_servers(&self) -> Option<Map<String, Value>> {
        let servers = self.mcp_servers.as_ref()?;
        let mut out = Map::new();
        for (name, cfg) in servers {
            if name != "hyprlayer"
                && cfg.is_object()
                && !self.disabled_mcp_servers.iter().any(|d| d == name)
            {
                out.insert(name.clone(), cfg.clone());
            }
        }
        (!out.is_empty()).then_some(out)
    }

    pub fn agy_tool_restrictions(&self) -> (Option<Vec<String>>, Vec<String>) {
        let allowed = (self.tools_explicit || !self.tools.is_empty()).then(|| {
            self.tools
                .iter()
                .map(|t| {
                    t.split_once('(')
                        .map(|(base, _)| base.trim().to_string())
                        .unwrap_or_else(|| t.clone())
                })
                .filter(|t| !t.is_empty())
                .collect()
        });
        let disallowed: Vec<String> = self
            .disallowed_tools
            .iter()
            .filter(|t| !t.contains('('))
            .cloned()
            .collect();
        (allowed, disallowed)
    }
}

pub fn normalize_effort(effort: &str, harness: Harness, model: Option<&str>) -> Option<String> {
    (crate::agent::support(harness).effort)(effort, model)
}

pub fn needed_git_vars_for_chat_agent(
    agent_key: &str,
    worktree: &Path,
    project_root: &Path,
    home: &Path,
    store_root: Option<&Path>,
) -> NeededGitVars {
    let all = list_claude_agents(Some(worktree), Some(home), store_root);
    let Some(agent) = find_agent_by_key(&all, agent_key, Some(project_root)) else {
        return NeededGitVars::default();
    };
    if agent.parse_error.is_some() {
        return NeededGitVars::default();
    }
    NeededGitVars {
        changed_files: agent.prompt.contains("{{changed_files}}"),
        diff: agent.prompt.contains("{{diff}}"),
        last_commit: agent.prompt.contains("{{last_commit}}"),
    }
}

pub fn agent_exists_in_list(
    agents: &[AgentFile],
    agent_key: &str,
    project_root: Option<&Path>,
) -> bool {
    find_agent_by_key(agents, agent_key, project_root).is_some()
}

pub fn resolve_chat_agent(input: &ChatAgentResolveInput<'_>) -> Result<ChatAgentSnapshot> {
    let all_agents = list_claude_agents(Some(input.worktree), Some(input.home), input.store_root);
    let Some(agent) = find_agent_by_key(&all_agents, input.agent_key, Some(input.project_root))
    else {
        return Err(CoreError::ChatAgentMissing {
            name: display_name_from_key(input.agent_key),
        });
    };
    if let Some(detail) = &agent.parse_error {
        return Err(CoreError::ChatAgentMalformed {
            name: agent.name.clone(),
            detail: detail.clone(),
        });
    }
    let overlay = resolve_overlay(&input.library.overlays, agent, Some(input.project_root));
    if !agent.managed && overlay.is_draft() {
        return Err(CoreError::ChatAgentDraft {
            name: agent.name.clone(),
        });
    }
    let chat_policy = ProtectionPolicy::from_overlay(&overlay, input.allow_network);

    let raw_text = read_agent_file_safe(Path::new(&agent.path)).ok_or_else(|| {
        CoreError::ChatAgentMalformed {
            name: agent.name.clone(),
            detail: "The agent file could not be read or exceeds 1 MiB.".into(),
        }
    })?;
    let frontmatter =
        parse_frontmatter_json(&raw_text).map_err(|detail| CoreError::ChatAgentMalformed {
            name: agent.name.clone(),
            detail,
        })?;

    let trusted_file = agent.source != "plugin" || agent.modified;
    let mcp_servers = trusted_file
        .then(|| {
            frontmatter
                .get("mcpServers")
                .and_then(Value::as_object)
                .cloned()
                .filter(|m| !m.is_empty())
        })
        .flatten();
    let hooks = trusted_file
        .then(|| frontmatter.get("hooks").cloned().filter(Value::is_object))
        .flatten();

    let claude_model = agent
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty() && *m != "inherit")
        .map(canonical_claude_model);
    let effort = effective_effort(agent, &overlay);
    let permission_mode = effective_permission_mode(agent, &overlay);

    let expanded_prompt = expand_helper_prompt(&agent.prompt, input.prompt_vars);
    let context_appendix = if overlay.context.is_empty() {
        String::new()
    } else {
        load_context_appendix(input.worktree, &overlay.context)
    };
    let preloaded_skills = load_preloaded_skills(
        input.worktree,
        input.skill_home,
        input.store_root,
        &agent.skills,
    );

    let restrict_skills = overlay.restrict_skills == Some(true);
    let denied_skills = if restrict_skills {
        if agent.skills.is_empty() {
            vec!["Skill".into()]
        } else {
            let mut denied = Vec::new();
            for skill in skills::list_skills(Some(input.worktree), input.skill_home) {
                if !agent.skills.iter().any(|allowed| allowed == &skill.name)
                    && !skill.name.contains(['(', ')', ','])
                {
                    push_unique(&mut denied, format!("Skill({})", skill.name));
                }
            }
            denied
        }
    } else {
        Vec::new()
    };

    let eff_name = claude_agent_name(agent);
    let (resolved_delegates, denied_delegates) =
        if !overlay.delegates.is_empty() || !chat_policy.is_empty() {
            let mut allowed = Vec::new();
            let mut denied = Vec::new();
            for peer in all_agents.iter().filter(|a| a.parse_error.is_none()) {
                let peer_name = claude_agent_name(peer);
                if peer.path == agent.path && peer_name == eff_name {
                    continue;
                }
                let peer_overlay =
                    resolve_overlay(&input.library.overlays, peer, Some(input.project_root));
                let peer_policy = ProtectionPolicy::from_overlay(&peer_overlay, false);
                let peer_blocked = (!peer.managed && peer_overlay.is_draft())
                    || (!chat_policy.is_empty()
                        && weaker_protection_reason(&peer_policy, &chat_policy).is_some());
                let delegate_ok = overlay.delegates.is_empty()
                    || delegate_matches(peer, &peer_name, &overlay.delegates, input.project_root);
                if !peer_blocked && delegate_ok {
                    push_unique(&mut allowed, peer_name.clone());
                    if peer.source == "plugin" && peer.modified && peer.name != peer_name {
                        push_unique(&mut allowed, peer.name.clone());
                    }
                } else {
                    push_unique(&mut denied, peer_name.clone());
                    if peer.source == "plugin" && peer.modified && peer.name != peer_name {
                        push_unique(&mut denied, peer.name.clone());
                    }
                }
            }
            (Some(allowed), denied)
        } else {
            (None, Vec::new())
        };

    let (known_mcp_servers, disabled_mcp_servers) = resolve_mcp_server_lists(
        input.worktree,
        input.home,
        agent.tools_explicit,
        &agent.tools,
        mcp_servers.as_ref(),
    );

    Ok(ChatAgentSnapshot {
        key: agents::overlay_key(agent, Some(input.project_root)),
        name: agent.name.clone(),
        source: agent.source.clone(),
        plugin: agent.plugin.clone(),
        file_path: agent.path.clone(),
        harness: overlay.harness,
        claude_model,
        harness_models: overlay.harness_models.clone(),
        effort,
        permission_mode,
        tools: agent.tools.clone(),
        tools_explicit: agent.tools_explicit,
        disallowed_tools: agent.disallowed_tools.clone(),
        disabled_mcp_servers,
        known_mcp_servers,
        skills: agent.skills.clone(),
        restrict_skills,
        delegates: overlay.delegates.clone(),
        resolved_delegates,
        denied_delegates,
        denied_skills,
        expanded_prompt,
        context_appendix,
        preloaded_skills,
        mcp_servers,
        hooks,
        use_default_model: false,
        network: overlay.network,
        outside_worktree: overlay.outside_worktree,
        rules: overlay.rules.clone(),
        allow_network: overlay.network == Some(false) && input.allow_network,
    })
}

pub async fn is_linked_git_worktree(git_bin: &Path, search_path: &OsString, cwd: &Path) -> bool {
    let rev_parse = |flag: &'static str| {
        let cmd = Exec::new(git_bin).cwd(cwd).env("PATH", search_path);
        async move {
            let out = cmd
                .args(["rev-parse", "--path-format=absolute", flag])
                .run()
                .await
                .ok()?;
            let trimmed = out.stdout.trim_end();
            if trimmed.is_empty() {
                return None;
            }
            dunce::canonicalize(trimmed).ok()
        }
    };
    let (Some(git_dir), Some(common_dir)) = (
        rev_parse("--git-dir").await,
        rev_parse("--git-common-dir").await,
    ) else {
        return false;
    };
    git_dir != common_dir && git_dir.starts_with(common_dir.join("worktrees"))
}

fn find_agent_by_key<'a>(
    agents: &'a [AgentFile],
    agent_key: &str,
    project_root: Option<&Path>,
) -> Option<&'a AgentFile> {
    agents.iter().find(|a| {
        overlay_lookup_keys(a, project_root)
            .iter()
            .any(|k| k == agent_key)
    })
}

fn display_name_from_key(agent_key: &str) -> String {
    if let Some(rest) = agent_key.strip_prefix("plugin:")
        && let Some((_, name)) = rest.split_once('/')
        && !name.is_empty()
    {
        return name.to_string();
    }
    let path_part = agent_key
        .split_once("::")
        .map(|(_, rel)| rel)
        .unwrap_or(agent_key);
    Path::new(path_part)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(agent_key)
        .to_string()
}

fn load_preloaded_skills(
    worktree: &Path,
    skill_home: &SkillHome,
    store_root: Option<&Path>,
    skill_names: &[String],
) -> Vec<PreloadedSkill> {
    if skill_names.is_empty() {
        return Vec::new();
    }
    let files = skills::list_skill_files(Some(worktree), skill_home, store_root, None);
    let mut out = Vec::new();
    let mut total = 0usize;
    for wanted in skill_names {
        if total >= MAX_PRELOADED_SKILLS_TOTAL_BYTES {
            break;
        }
        let Some(skill) = files
            .iter()
            .find(|s| s.name == *wanted || s.agent_ref == *wanted)
        else {
            continue;
        };
        let Ok(raw) =
            skills::read_skill_file(Some(worktree), skill_home, None, Path::new(&skill.path))
        else {
            continue;
        };
        let remaining = MAX_PRELOADED_SKILLS_TOTAL_BYTES.saturating_sub(total);
        let cap = remaining.min(MAX_PRELOADED_SKILL_BYTES);
        let body = if raw.len() > cap {
            let mut end = cap;
            while end > 0 && !raw.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}\n... (truncated)", &raw[..end])
        } else {
            raw
        };
        total += body.len();
        out.push(PreloadedSkill {
            name: skill.name.clone(),
            body,
        });
    }
    out
}

fn resolve_mcp_server_lists(
    worktree: &Path,
    home: &Path,
    tools_explicit: bool,
    tools: &[String],
    agent_mcp: Option<&Map<String, Value>>,
) -> (Vec<String>, Vec<String>) {
    let discovered: Vec<String> = agents::mcp_servers(Some(worktree), Some(home))
        .into_iter()
        .map(|s| s.name)
        .collect();
    let disabled = if tools_explicit {
        discovered
            .iter()
            .filter(|name| {
                name.as_str() != "hyprlayer"
                    && !tools
                        .iter()
                        .any(|t| t.starts_with(&format!("mcp__{name}__")))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let known = discovered
        .into_iter()
        .chain(agent_mcp.into_iter().flat_map(|m| m.keys().cloned()))
        .fold(Vec::new(), |mut acc, name| {
            push_unique(&mut acc, name);
            acc
        });
    (known, disabled)
}

pub fn agent_has_agent_tool(
    tools: &[String],
    tools_explicit: bool,
    disallowed_tools: &[String],
) -> bool {
    if disallowed_tools.iter().any(|t| t == "Agent" || t == "Task") {
        return false;
    }
    if !tools_explicit {
        return true;
    }
    tools
        .iter()
        .any(|t| t == "Agent" || t == "Task" || t.starts_with("Agent("))
}

impl ProtectionPolicy {
    pub fn from_overlay(overlay: &AgentOverlay, allow_network: bool) -> Self {
        Self {
            network_off: overlay.network == Some(false) && !allow_network,
            confined: overlay.outside_worktree == Some(false),
            rules: overlay.rules.clone(),
        }
    }
}

impl WorkshopCapabilities {
    pub fn from_overlay(overlay: &AgentOverlay, has_agent_tool: bool) -> Self {
        Self {
            restrict_skills: overlay.restrict_skills == Some(true),
            has_delegates: !overlay.delegates.is_empty(),
            has_agent_tool,
        }
    }
}

fn network_block_detail(
    agent_name: &str,
    overlay: &AgentOverlay,
    caps: WorkshopCapabilities,
    harness: Harness,
    permission_mode: Option<PermissionMode>,
    server_os: &str,
    network_detail: String,
) -> (String, bool) {
    let without_net = ProtectionPolicy::from_overlay(overlay, true);
    match check_agent_limits_for_mode(
        agent_name,
        &without_net,
        caps,
        harness,
        permission_mode,
        server_os,
    ) {
        Ok(_) => (network_detail, true),
        Err(CoreError::ChatAgentProtectionUnsupported {
            protection: AgentProtectionKind::OutsideWorktree,
            ..
        }) => {
            let provider = network_detail
                .strip_suffix(" can't keep this agent offline")
                .unwrap_or_else(|| harness.display_name());
            (
                format!("{provider} can't keep this agent offline or in the worktree"),
                false,
            )
        }
        Err(CoreError::ChatAgentRuleUntranslatable { detail, .. }) => (detail, false),
        Err(other) => (other.to_string(), false),
    }
}

pub fn agent_limit_block(
    agent_name: &str,
    overlay: &AgentOverlay,
    has_agent_tool: bool,
    harness: Harness,
    permission_mode: Option<PermissionMode>,
    allow_network: bool,
    server_os: &str,
) -> Option<(String, bool)> {
    let caps = WorkshopCapabilities::from_overlay(overlay, has_agent_tool);
    let policy = ProtectionPolicy::from_overlay(overlay, allow_network);
    let err = check_agent_limits_for_mode(
        agent_name,
        &policy,
        caps,
        harness,
        permission_mode,
        server_os,
    )
    .err()?;
    Some(match err {
        CoreError::ChatAgentProtectionUnsupported {
            protection: AgentProtectionKind::Network,
            detail,
            ..
        } => network_block_detail(
            agent_name,
            overlay,
            caps,
            harness,
            permission_mode,
            server_os,
            detail,
        ),
        CoreError::ChatAgentProtectionUnsupported { detail, .. }
        | CoreError::ChatAgentRuleUntranslatable { detail, .. } => (detail, false),
        other => (other.to_string(), false),
    })
}

pub fn protection_block_for_overlay(
    agent_name: &str,
    overlay: &AgentOverlay,
    harness: Harness,
    permission_mode: Option<PermissionMode>,
    allow_network: bool,
    server_os: &str,
) -> Option<(String, bool)> {
    agent_limit_block(
        agent_name,
        overlay,
        true,
        harness,
        permission_mode,
        allow_network,
        server_os,
    )
}
