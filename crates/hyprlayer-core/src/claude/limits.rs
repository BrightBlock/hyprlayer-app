use std::path::Path;

use hyprlayer_models::{Harness, PermissionMode};
use serde_json::{Map, Value, json};

use crate::agent_protections::{
    AgentLimitConfig, ConfinedPaths, ProtectionPolicy, validate_and_normalize_rules_with,
};
use crate::contract::rules::{AgentRuleAction, RuleTarget};
use crate::contract::support::{AgentLimit, LimitSupport};

use super::helpers::{HelperGuardPolicy, push_unique};
use super::settings_check::claude_protected_settings_paths;

pub fn limit_support(limit: AgentLimit<'_>) -> LimitSupport {
    match limit {
        AgentLimit::NetworkOff { is_windows: true } => {
            LimitSupport::refused("Claude on Windows can't keep this agent offline")
        }
        AgentLimit::OutsideWorktree {
            is_windows: true, ..
        } => LimitSupport::refused("Claude on Windows can't keep this agent in the worktree"),
        AgentLimit::Rule { target, .. } if !rule_supported(target) => LimitSupport::UNSUPPORTED,
        AgentLimit::Tools
        | AgentLimit::Mcp
        | AgentLimit::SkillsPreload
        | AgentLimit::RestrictSkills
        | AgentLimit::Delegates
        | AgentLimit::DelegatesToggle
        | AgentLimit::Memory
        | AgentLimit::AutoMode
        | AgentLimit::NetworkOff { is_windows: false }
        | AgentLimit::OutsideWorktree {
            is_windows: false, ..
        }
        | AgentLimit::SandboxDefaultMode
        | AgentLimit::Rule { .. } => LimitSupport::Supported,
    }
}

fn rule_supported(target: &RuleTarget) -> bool {
    match target {
        RuleTarget::Bash { .. } | RuleTarget::PowerShell { .. } => true,
        RuleTarget::Tool { name, .. } => {
            name.starts_with("mcp__")
                || matches!(
                    name.as_str(),
                    "Read"
                        | "Write"
                        | "Edit"
                        | "MultiEdit"
                        | "NotebookEdit"
                        | "WebFetch"
                        | "WebSearch"
                        | "Skill"
                        | "Agent"
                        | "Task"
                )
        }
    }
}

pub fn tools_flag(config: &AgentLimitConfig) -> Option<Vec<String>> {
    if !config.tools_explicit && config.tools.is_empty() {
        return None;
    }
    let builtins: Vec<String> = config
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

pub fn mcp_allowed_tools(config: &AgentLimitConfig, policy: &ProtectionPolicy) -> Vec<String> {
    if !policy.is_empty() {
        return Vec::new();
    }
    config
        .tools
        .iter()
        .filter(|t| t.starts_with("mcp__"))
        .cloned()
        .collect()
}

pub fn extra_disallowed_tools(
    config: &AgentLimitConfig,
    policy: &ProtectionPolicy,
    denied_skills: &[String],
    denied_delegates: &[String],
) -> Vec<String> {
    let delegate_rules = denied_delegates
        .iter()
        .filter(|n| !n.contains(['(', ')', ',']))
        .map(|n| format!("Agent({n})"));
    let mcp_rules = config
        .disabled_mcp_servers
        .iter()
        .map(|server| format!("mcp__{server}__*"));
    let network_rules = policy
        .network_off
        .then_some(["WebFetch", "WebSearch"])
        .into_iter()
        .flatten()
        .map(str::to_string);
    denied_skills
        .iter()
        .cloned()
        .chain(delegate_rules)
        .chain(mcp_rules)
        .chain(network_rules)
        .fold(config.disallowed_tools.clone(), |mut acc, item| {
            push_unique(&mut acc, item);
            acc
        })
}

pub fn sandbox_settings(
    agent_name: &str,
    policy: &ProtectionPolicy,
    confined_paths: Option<&ConfinedPaths>,
    claude_config_dir: &Path,
    worktree: &Path,
) -> Option<Map<String, Value>> {
    if policy.is_empty() {
        return None;
    }
    let sandbox = policy.has_sandbox().then(|| {
        (
            "sandbox".to_string(),
            build_sandbox_section(policy, confined_paths, claude_config_dir, worktree),
        )
    });
    let permissions = build_permissions_section(agent_name, policy, confined_paths);
    let perms_entry =
        (!permissions.is_empty()).then(|| ("permissions".to_string(), Value::Object(permissions)));
    let root: Map<String, Value> = sandbox.into_iter().chain(perms_entry).collect();
    (!root.is_empty()).then_some(root)
}

fn build_sandbox_section(
    policy: &ProtectionPolicy,
    confined_paths: Option<&ConfinedPaths>,
    claude_config_dir: &Path,
    worktree: &Path,
) -> Value {
    let network_off_entries = policy.network_off.then(|| {
        [
            ("strictAllowlist".to_string(), Value::Bool(true)),
            ("allowedDomains".to_string(), json!([])),
            ("deniedDomains".to_string(), json!(["*"])),
        ]
    });
    let network: Map<String, Value> = [
        ("allowAllUnixSockets".to_string(), Value::Bool(false)),
        ("allowUnixSockets".to_string(), json!([])),
    ]
    .into_iter()
    .chain(network_off_entries.into_iter().flatten())
    .collect();

    let fs = build_sandbox_filesystem(policy, confined_paths, claude_config_dir, worktree);
    let sandbox: Map<String, Value> = [
        ("enabled".to_string(), Value::Bool(true)),
        ("failIfUnavailable".to_string(), Value::Bool(true)),
        ("allowUnsandboxedCommands".to_string(), Value::Bool(false)),
        ("autoAllowBashIfSandboxed".to_string(), Value::Bool(false)),
        ("network".to_string(), Value::Object(network)),
        ("filesystem".to_string(), Value::Object(fs)),
    ]
    .into_iter()
    .collect();
    Value::Object(sandbox)
}

fn build_sandbox_filesystem(
    policy: &ProtectionPolicy,
    confined_paths: Option<&ConfinedPaths>,
    claude_config_dir: &Path,
    worktree: &Path,
) -> Map<String, Value> {
    let paths_as_strings = |paths: Vec<std::path::PathBuf>| -> Vec<String> {
        paths
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    };
    let protected_writes =
        paths_as_strings(claude_protected_settings_paths(claude_config_dir, worktree));
    let git_ro = policy
        .confined
        .then_some(confined_paths)
        .flatten()
        .map(|paths| paths_as_strings(paths.git_read_only_paths()))
        .into_iter()
        .flatten();
    let deny_write: Vec<String> = protected_writes.into_iter().chain(git_ro).collect();

    let scoped_entries: Vec<(String, Value)> = if policy.confined {
        confined_paths
            .map(|paths| {
                let allow_write = paths_as_strings(paths.sandbox_write_roots());
                let allow_read = paths_as_strings(paths.sandbox_read_roots());
                let deny_read = paths_as_strings(paths.secret_deny_read_paths());
                std::iter::once(("allowWrite".to_string(), json!(allow_write)))
                    .chain(
                        (!allow_read.is_empty())
                            .then(|| ("allowRead".to_string(), json!(allow_read))),
                    )
                    .chain(
                        (!deny_read.is_empty()).then(|| ("denyRead".to_string(), json!(deny_read))),
                    )
                    .collect()
            })
            .unwrap_or_default()
    } else {
        vec![("allowWrite".to_string(), json!(["/"]))]
    };

    scoped_entries
        .into_iter()
        .chain(std::iter::once((
            "denyWrite".to_string(),
            json!(deny_write),
        )))
        .collect()
}

fn build_permissions_section(
    agent_name: &str,
    policy: &ProtectionPolicy,
    confined_paths: Option<&ConfinedPaths>,
) -> Map<String, Value> {
    let block_reads = (policy.has_sandbox() && policy.confined).then(|| {
        (
            "blockReadsOutsideWorkingDirectories".to_string(),
            Value::Bool(true),
        )
    });
    let secret_read_denies = policy
        .confined
        .then_some(confined_paths)
        .flatten()
        .into_iter()
        .flat_map(ConfinedPaths::secret_deny_read_paths)
        .map(|secret| {
            let s = secret.to_string_lossy();
            let rule_path = if s.starts_with('/') {
                format!("/{s}")
            } else {
                s.into_owned()
            };
            format!("Read({rule_path})")
        });
    let normalized = validate_and_normalize_rules_with(
        &policy.rules,
        Harness::Claude,
        agent_name,
        limit_support,
    )
    .unwrap_or_default();
    let rules_for = |want: AgentRuleAction| -> Vec<String> {
        normalized
            .iter()
            .filter(|rule| rule.action == want)
            .map(|rule| rule.pattern.clone())
            .collect()
    };
    let perm_deny: Vec<String> = policy
        .network_off
        .then(|| "WebFetch(domain:*)".to_string())
        .into_iter()
        .chain(secret_read_denies)
        .chain(rules_for(AgentRuleAction::Deny))
        .collect();
    let perm_ask = rules_for(AgentRuleAction::Ask);
    let perm_allow = rules_for(AgentRuleAction::Allow);

    block_reads
        .into_iter()
        .chain((!perm_deny.is_empty()).then(|| ("deny".to_string(), json!(perm_deny))))
        .chain((!perm_ask.is_empty()).then(|| ("ask".to_string(), json!(perm_ask))))
        .chain((!perm_allow.is_empty()).then(|| ("allow".to_string(), json!(perm_allow))))
        .collect()
}

pub fn guard_policy(
    config: &AgentLimitConfig,
    helper_name: String,
    policy: &ProtectionPolicy,
    parent_mode: PermissionMode,
    confined_paths: Option<&ConfinedPaths>,
    claude_config_dir: &Path,
    worktree: &Path,
) -> Option<HelperGuardPolicy> {
    let allowed_delegates = config.resolved_delegates.clone();
    let allowed_skills = config.restrict_skills.then(|| config.skills.clone());
    let confined_write_roots = policy.confined.then(|| {
        confined_paths
            .map(ConfinedPaths::file_tool_write_roots)
            .unwrap_or_default()
    });
    let protected_write_paths = policy
        .has_sandbox()
        .then(|| claude_protected_settings_paths(claude_config_dir, worktree))
        .into_iter()
        .flatten()
        .chain(
            policy
                .confined
                .then_some(confined_paths)
                .flatten()
                .into_iter()
                .flat_map(ConfinedPaths::git_read_only_paths),
        )
        .collect();
    let protected_read_paths = policy
        .confined
        .then_some(confined_paths)
        .flatten()
        .map(ConfinedPaths::secret_deny_read_paths)
        .unwrap_or_default();
    let strict_mcp = !policy.is_empty();
    let needs_guard = allowed_delegates.is_some() || allowed_skills.is_some() || strict_mcp;
    needs_guard.then(|| HelperGuardPolicy {
        helper_name,
        permission_mode: None,
        parent_mode,
        allowed_delegates,
        allowed_skills,
        safe_delegates: strict_mcp.then(|| config.resolved_delegates.clone().unwrap_or_default()),
        deny_all: false,
        rules: policy.rules.clone(),
        confined_write_roots,
        confined_read_roots: None,
        protected_write_paths,
        protected_read_paths,
        network_off: policy.network_off,
        strict_mcp,
        harness: Some(Harness::Claude),
    })
}

pub fn merged_mcp_config(
    policy: &ProtectionPolicy,
    mcp_servers: Option<&Map<String, Value>>,
    base_mcp_config: Option<&str>,
) -> Option<String> {
    if !policy.is_empty() {
        return Some(
            base_mcp_config
                .map(str::to_string)
                .unwrap_or_else(|| r#"{"mcpServers":{}}"#.into()),
        );
    }
    let servers = mcp_servers.filter(|m| !m.is_empty())?;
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
