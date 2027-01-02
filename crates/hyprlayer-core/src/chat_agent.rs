use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode, SessionAgentHelpers};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::agent_helpers::{
    HelperGuardPolicy, NeededGitVars, delegate_matches, expand_helper_prompt,
    load_context_appendix, push_unique, read_agent_file_safe,
};
use crate::agent_protections::{
    ConfinedPaths, OpenCodeRulePlan, ProtectionPolicy, WorkshopCapabilities,
    claude_protected_settings_paths, opencode_action_for_tool, opencode_mcp_server_prefix,
    translate_opencode_rule, validate_and_normalize_rules, weaker_protection_reason,
};
use crate::agents::{
    self, AgentFile, AgentRule, AgentRuleAction, canonical_claude_model, claude_agent_name,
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
        self.permission_mode
            .filter(|m| !(harness == Harness::Opencode && *m == PermissionMode::Auto))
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

    pub fn claude_tools_flag(&self) -> Option<Vec<String>> {
        if !self.tools_explicit && self.tools.is_empty() {
            return None;
        }
        let builtins: Vec<String> = self
            .tools
            .iter()
            .filter(|t| !t.starts_with("mcp__"))
            .map(|t| {
                t.split_once('(')
                    .map(|(base, _)| base.trim().to_string())
                    .unwrap_or_else(|| t.clone())
            })
            .filter(|t| !t.is_empty())
            .fold(Vec::new(), |mut acc, item| {
                push_unique(&mut acc, item);
                acc
            });
        Some(builtins)
    }

    pub fn claude_mcp_allowed_tools(&self) -> Vec<String> {
        if !self.protection_policy().is_empty() {
            return Vec::new();
        }
        self.tools
            .iter()
            .filter(|t| t.starts_with("mcp__"))
            .cloned()
            .collect()
    }

    pub fn claude_extra_disallowed_tools(&self) -> Vec<String> {
        let mut out = self.disallowed_tools.clone();
        for skill_rule in &self.denied_skills {
            push_unique(&mut out, skill_rule.clone());
        }
        for rule in agents::agent_deny_rules(&self.denied_delegates) {
            push_unique(&mut out, rule);
        }
        for server in &self.disabled_mcp_servers {
            push_unique(&mut out, format!("mcp__{server}__*"));
        }
        if self.protection_policy().network_off {
            push_unique(&mut out, "WebFetch".into());
            push_unique(&mut out, "WebSearch".into());
        }
        out
    }

    pub fn claude_sandbox_settings(
        &self,
        confined_paths: Option<&ConfinedPaths>,
        claude_config_dir: &Path,
        worktree: &Path,
    ) -> Option<Map<String, Value>> {
        let policy = self.protection_policy();
        if policy.is_empty() {
            return None;
        }
        let mut root = Map::new();
        let mut permissions = Map::new();
        if policy.has_sandbox() {
            let mut sandbox = Map::new();
            sandbox.insert("enabled".into(), Value::Bool(true));
            sandbox.insert("failIfUnavailable".into(), Value::Bool(true));
            sandbox.insert("allowUnsandboxedCommands".into(), Value::Bool(false));
            sandbox.insert("autoAllowBashIfSandboxed".into(), Value::Bool(false));
            let mut network = Map::new();
            network.insert("allowAllUnixSockets".into(), Value::Bool(false));
            network.insert("allowUnixSockets".into(), json!([]));
            if policy.network_off {
                network.insert("strictAllowlist".into(), Value::Bool(true));
                network.insert("allowedDomains".into(), json!([]));
                network.insert("deniedDomains".into(), json!(["*"]));
            }
            sandbox.insert("network".into(), Value::Object(network));
            let mut deny_write: Vec<String> =
                claude_protected_settings_paths(claude_config_dir, worktree)
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
            let mut deny_read = Vec::new();
            let mut fs = Map::new();
            if policy.confined {
                if let Some(paths) = confined_paths {
                    let allow_write: Vec<String> = paths
                        .sandbox_write_roots()
                        .into_iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    let allow_read: Vec<String> = paths
                        .sandbox_read_roots()
                        .into_iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    for guarded in paths.git_read_only_paths() {
                        deny_write.push(guarded.to_string_lossy().into_owned());
                    }
                    for secret in paths.secret_deny_read_paths() {
                        deny_read.push(secret.to_string_lossy().into_owned());
                    }
                    fs.insert("allowWrite".into(), json!(allow_write));
                    if !allow_read.is_empty() {
                        fs.insert("allowRead".into(), json!(allow_read));
                    }
                    if !deny_read.is_empty() {
                        fs.insert("denyRead".into(), json!(deny_read));
                    }
                }
                permissions.insert(
                    "blockReadsOutsideWorkingDirectories".into(),
                    Value::Bool(true),
                );
            } else {
                fs.insert("allowWrite".into(), json!(["/"]));
            }
            fs.insert("denyWrite".into(), json!(deny_write));
            sandbox.insert("filesystem".into(), Value::Object(fs));
            root.insert("sandbox".into(), Value::Object(sandbox));
        }
        let mut perm_deny: Vec<String> = Vec::new();
        let mut perm_ask: Vec<String> = Vec::new();
        let mut perm_allow: Vec<String> = Vec::new();
        if policy.network_off {
            perm_deny.push("WebFetch(domain:*)".into());
        }
        if policy.confined
            && let Some(paths) = confined_paths
        {
            for secret in paths.secret_deny_read_paths() {
                let s = secret.to_string_lossy();
                let rule_path = if s.starts_with('/') {
                    format!("/{s}")
                } else {
                    s.into_owned()
                };
                perm_deny.push(format!("Read({rule_path})"));
            }
        }
        if let Ok(normalized) =
            validate_and_normalize_rules(&policy.rules, Harness::Claude, &self.name)
            && !normalized.is_empty()
        {
            for rule in normalized {
                match rule.action {
                    AgentRuleAction::Deny => perm_deny.push(rule.pattern),
                    AgentRuleAction::Ask => perm_ask.push(rule.pattern),
                    AgentRuleAction::Allow => perm_allow.push(rule.pattern),
                }
            }
        }
        if !perm_deny.is_empty() {
            permissions.insert("deny".into(), json!(perm_deny));
        }
        if !perm_ask.is_empty() {
            permissions.insert("ask".into(), json!(perm_ask));
        }
        if !perm_allow.is_empty() {
            permissions.insert("allow".into(), json!(perm_allow));
        }
        if !permissions.is_empty() {
            root.insert("permissions".into(), Value::Object(permissions));
        }
        (!root.is_empty()).then_some(root)
    }

    pub fn claude_guard_policy(
        &self,
        parent_mode: PermissionMode,
        confined_paths: Option<&ConfinedPaths>,
        claude_config_dir: &Path,
        worktree: &Path,
    ) -> Option<HelperGuardPolicy> {
        let policy = self.protection_policy();
        let allowed_delegates = self.resolved_delegates.clone();
        let allowed_skills = self.restrict_skills.then(|| self.skills.clone());
        let confined_write_roots = policy.confined.then(|| {
            confined_paths
                .map(ConfinedPaths::file_tool_write_roots)
                .unwrap_or_default()
        });
        let mut protected_write_paths = if policy.has_sandbox() {
            claude_protected_settings_paths(claude_config_dir, worktree)
        } else {
            Vec::new()
        };
        if policy.confined
            && let Some(paths) = confined_paths
        {
            protected_write_paths.extend(paths.git_read_only_paths());
        }
        let protected_read_paths = if policy.confined {
            confined_paths
                .map(ConfinedPaths::secret_deny_read_paths)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let strict_mcp = !policy.is_empty();
        let needs_guard = allowed_delegates.is_some() || allowed_skills.is_some() || strict_mcp;
        if !needs_guard {
            return None;
        }
        Some(HelperGuardPolicy {
            helper_name: self.claude_name(),
            permission_mode: None,
            parent_mode,
            allowed_delegates,
            allowed_skills,
            safe_delegates: strict_mcp.then(|| self.resolved_delegates.clone().unwrap_or_default()),
            deny_all: false,
            rules: policy.rules,
            confined_write_roots,
            confined_read_roots: None,
            protected_write_paths,
            protected_read_paths,
            network_off: policy.network_off,
            strict_mcp,
            harness: Some(Harness::Claude),
        })
    }

    pub fn claude_merged_mcp_config(&self, base_mcp_config: Option<&str>) -> Option<String> {
        if !self.protection_policy().is_empty() {
            return Some(
                base_mcp_config
                    .map(str::to_string)
                    .unwrap_or_else(|| r#"{"mcpServers":{}}"#.into()),
            );
        }
        let servers = self.mcp_servers.as_ref().filter(|m| !m.is_empty())?;
        let mut root: Map<String, Value> = base_mcp_config
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let entry = root
            .entry("mcpServers".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        if let Some(target) = entry.as_object_mut() {
            for (name, cfg) in servers {
                if name != "hyprlayer" && !target.contains_key(name) {
                    target.insert(name.clone(), cfg.clone());
                }
            }
        }
        Some(Value::Object(root).to_string())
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

    pub fn opencode_permissions(
        &self,
        mode: Option<PermissionMode>,
        config_files: &[PathBuf],
    ) -> Vec<Value> {
        let mut rules = match mode {
            Some(m) if m != PermissionMode::Auto => {
                crate::opencode::permissions::spawn_rules(m, config_files, None)
            }
            _ => Vec::new(),
        };
        let push_rule = |rules: &mut Vec<Value>, action: &str, resource: &str, effect: &str| {
            rules.push(json!({
                "action": action,
                "resource": resource,
                "effect": effect,
            }));
        };
        let tools_limited = self.tools_explicit || !self.tools.is_empty();
        let allowed_actions = if tools_limited {
            mapped_opencode_actions(&self.tools)
        } else {
            Vec::new()
        };
        if tools_limited {
            for standard in [
                "read",
                "edit",
                "shell",
                "glob",
                "grep",
                "webfetch",
                "websearch",
                "subagent",
                "skill",
            ] {
                if !allowed_actions.iter().any(|a| a == standard) {
                    push_rule(&mut rules, standard, "*", "deny");
                }
            }
        }
        for server in &self.disabled_mcp_servers {
            push_rule(&mut rules, &opencode_mcp_server_prefix(server), "*", "deny");
        }
        let mut whole_disallowed = Vec::new();
        let mut denied_skill_names = Vec::new();
        let mut denied_task_names = Vec::new();
        for tool in &self.disallowed_tools {
            if let Some((base, rest)) = tool.split_once('(') {
                let target = rest.trim_end_matches(')').trim();
                match base.trim() {
                    "Skill" if !target.is_empty() => {
                        push_unique(&mut denied_skill_names, target.into())
                    }
                    "Agent" | "Task" if !target.is_empty() => {
                        push_unique(&mut denied_task_names, target.into())
                    }
                    _ => {}
                }
            } else if let Some(action) = opencode_action_for_tool(tool) {
                push_unique(&mut whole_disallowed, action.clone());
                push_rule(&mut rules, &action, "*", "deny");
            }
        }
        let skill_tool_enabled = (!tools_limited || allowed_actions.iter().any(|a| a == "skill"))
            && !whole_disallowed.iter().any(|a| a == "skill");
        if self.restrict_skills {
            push_rule(&mut rules, "skill", "*", "deny");
            if skill_tool_enabled {
                for skill in &self.skills {
                    if !denied_skill_names.iter().any(|d| d == skill) {
                        push_rule(&mut rules, "skill", skill, "allow");
                    }
                }
            }
        } else if skill_tool_enabled {
            for skill in &denied_skill_names {
                push_rule(&mut rules, "skill", skill, "deny");
            }
        }
        let subagent_tool_enabled = self.has_agent_tool()
            && (!tools_limited || allowed_actions.iter().any(|a| a == "subagent"))
            && !whole_disallowed.iter().any(|a| a == "subagent");
        if !subagent_tool_enabled {
            push_rule(&mut rules, "subagent", "*", "deny");
        } else if let Some(allowed) = &self.resolved_delegates {
            push_rule(&mut rules, "subagent", "*", "deny");
            for name in allowed {
                if !denied_task_names.iter().any(|d| d == name) {
                    push_rule(&mut rules, "subagent", name, "allow");
                }
            }
        } else {
            for name in &denied_task_names {
                push_rule(&mut rules, "subagent", name, "deny");
            }
        }
        if let Ok(normalized) =
            validate_and_normalize_rules(&self.rules, Harness::Opencode, &self.name)
            && !normalized.is_empty()
        {
            let user_shell_denies: Vec<Value> = rules
                .iter()
                .filter(|r| {
                    r.get("action").and_then(Value::as_str) == Some("shell")
                        && r.get("effect").and_then(Value::as_str) == Some("deny")
                })
                .cloned()
                .collect();
            let shell_already_denied = opencode_action_blanket_denied(&rules, "shell");
            let mut blanket_shell_deny = false;
            let mut has_shell_rules = false;
            let mut blanket_webfetch_deny = false;
            let mut has_webfetch_arg_rules = false;
            let mut webfetch_deny_patterns = Vec::new();
            // WHY: OpenCode evaluates permissions last-match-wins, so emit Allow, then Ask, then Deny.
            for want in [
                AgentRuleAction::Allow,
                AgentRuleAction::Ask,
                AgentRuleAction::Deny,
            ] {
                for rule in normalized.iter().filter(|r| r.action == want) {
                    let Some(plan) = translate_opencode_rule(&rule.target, want) else {
                        continue;
                    };
                    match plan {
                        OpenCodeRulePlan::Shell { blanket_deny } => {
                            has_shell_rules = true;
                            blanket_shell_deny |= blanket_deny;
                        }
                        OpenCodeRulePlan::WebFetch { deny_patterns } => {
                            has_webfetch_arg_rules = true;
                            for pat in deny_patterns {
                                if pat == "*" {
                                    blanket_webfetch_deny = true;
                                } else {
                                    push_unique(&mut webfetch_deny_patterns, pat);
                                }
                            }
                        }
                        OpenCodeRulePlan::Direct { action, resource } => {
                            if want == AgentRuleAction::Allow
                                && (mode == Some(PermissionMode::DontAsk)
                                    || (mode == Some(PermissionMode::Plan) && action == "edit")
                                    || opencode_action_blanket_denied(&rules, &action))
                            {
                                continue;
                            }
                            if want == AgentRuleAction::Ask
                                && opencode_action_blanket_denied(&rules, &action)
                            {
                                continue;
                            }
                            let effect = match want {
                                AgentRuleAction::Allow => "allow",
                                AgentRuleAction::Ask if mode == Some(PermissionMode::DontAsk) => {
                                    "deny"
                                }
                                AgentRuleAction::Ask => "ask",
                                AgentRuleAction::Deny => "deny",
                            };
                            push_rule(&mut rules, &action, &resource, effect);
                        }
                    }
                }
            }
            if blanket_shell_deny {
                push_rule(&mut rules, "shell", "*", "deny");
            } else if has_shell_rules && !shell_already_denied {
                push_rule(&mut rules, "shell", "*", "ask");
                rules.extend(user_shell_denies);
            }
            let user_wf = crate::opencode::permissions::user_webfetch_policy(config_files, None);
            let webfetch_already_denied =
                opencode_action_blanket_denied(&rules, "webfetch") || user_wf.is_blanket_denied();
            if blanket_webfetch_deny {
                push_rule(&mut rules, "webfetch", "*", "deny");
            } else if has_webfetch_arg_rules && !webfetch_already_denied {
                push_rule(&mut rules, "webfetch", "*", "ask");
                rules.extend(user_wf.deny_rules());
                for pat in &webfetch_deny_patterns {
                    push_rule(&mut rules, "webfetch", pat, "deny");
                }
            }
        }
        rules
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
    let effort = effort.trim();
    if effort.is_empty() {
        return None;
    }
    match harness {
        Harness::Claude => {
            let lower_model = model.unwrap_or_default().to_ascii_lowercase();
            if lower_model.contains("haiku") {
                return None;
            }
            if effort == "ultracode" {
                let is_opus = lower_model.is_empty() || lower_model.contains("opus");
                return is_opus.then(|| "ultracode".into());
            }
            matches!(effort, "low" | "medium" | "high" | "xhigh" | "max")
                .then(|| effort.to_string())
        }
        Harness::Codex => matches!(effort, "minimal" | "low" | "medium" | "high" | "xhigh")
            .then(|| effort.to_string()),
        Harness::Opencode => {
            matches!(effort, "low" | "medium" | "high" | "xhigh" | "max").then(|| effort.into())
        }
        Harness::Antigravity => matches!(
            effort,
            "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
        )
        .then(|| effort.to_string()),
    }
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

    let disabled_mcp_servers = if agent.tools_explicit {
        agents::mcp_servers(Some(input.worktree), Some(input.home))
            .into_iter()
            .map(|s| s.name)
            .filter(|name| {
                name != "hyprlayer"
                    && !agent
                        .tools
                        .iter()
                        .any(|t| t.starts_with(&format!("mcp__{name}__")))
            })
            .collect()
    } else {
        Vec::new()
    };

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

fn mapped_opencode_actions(tools: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for tool in tools {
        if let Some(action) = opencode_action_for_tool(tool) {
            push_unique(&mut out, action);
        }
    }
    out
}

fn opencode_action_blanket_denied(rules: &[Value], action: &str) -> bool {
    rules
        .iter()
        .rev()
        .find(|r| {
            let a = r.get("action").and_then(Value::as_str);
            let res = r.get("resource").and_then(Value::as_str);
            (a == Some(action) || a == Some("*")) && res == Some("*")
        })
        .is_some_and(|r| r.get("effect").and_then(Value::as_str) == Some("deny"))
}
