use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use hyprlayer_models::{AgentProtectionKind, Harness, PermissionMode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::agents::{AgentOverlay, AgentRule, AgentRuleAction};
use crate::antigravity::guard::{command_base_name, git_subcommand};
use crate::error::{CoreError, Result};
use crate::shell;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionPolicy {
    #[serde(default)]
    pub network_off: bool,
    #[serde(default)]
    pub confined: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AgentRule>,
}

impl ProtectionPolicy {
    pub fn from_overlay(overlay: &AgentOverlay, allow_network: bool) -> Self {
        Self {
            network_off: overlay.network == Some(false) && !allow_network,
            confined: overlay.outside_worktree == Some(false),
            rules: overlay.rules.clone(),
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.network_off && !self.confined && self.rules.is_empty()
    }

    pub fn has_sandbox(&self) -> bool {
        self.network_off || self.confined
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleTarget {
    Bash { prefix: Option<String>, exact: bool },
    PowerShell { prefix: Option<String>, exact: bool },
    Tool { name: String, arg: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedRule {
    pub action: AgentRuleAction,
    pub pattern: String,
    pub target: RuleTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleVerdict {
    Allow,
    Ask(String),
    Deny(String),
}

pub fn action_rank(action: AgentRuleAction) -> u8 {
    match action {
        AgentRuleAction::Allow => 0,
        AgentRuleAction::Ask => 1,
        AgentRuleAction::Deny => 2,
    }
}

pub fn parse_rule_pattern(raw: &str) -> std::result::Result<RuleTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("rule pattern is empty".into());
    }
    if trimmed == "*" || trimmed == "**" {
        return Err("wildcard '*' alone is not a valid rule pattern".into());
    }
    if let Some((tool_part, rest)) = trimmed.split_once('(') {
        let Some(inner) = rest.strip_suffix(')') else {
            return Err(format!("rule '{trimmed}' is missing a closing ')'"));
        };
        let tool = tool_part.trim();
        let arg = inner.trim();
        if tool.is_empty() {
            return Err(format!("rule '{trimmed}' has no tool name"));
        }
        if tool == "*" || tool.contains(char::is_whitespace) || tool.contains(')') {
            return Err(format!("rule '{trimmed}' has an invalid tool name"));
        }
        if arg.is_empty() {
            return Err(format!("rule '{trimmed}' has empty parentheses"));
        }
        if matches!(tool, "Bash" | "PowerShell") {
            let (prefix, exact) = parse_shell_arg(arg)?;
            return Ok(if tool == "Bash" {
                RuleTarget::Bash { prefix, exact }
            } else {
                RuleTarget::PowerShell { prefix, exact }
            });
        }
        if arg == "*" || arg == ":*" {
            return Ok(RuleTarget::Tool {
                name: tool.to_string(),
                arg: None,
            });
        }
        if tool == "WebFetch"
            && let Some(domain) = arg.strip_prefix("domain:")
            && domain.trim().trim_end_matches('.').is_empty()
        {
            return Err(format!("rule '{trimmed}' has an empty domain"));
        }
        Ok(RuleTarget::Tool {
            name: tool.to_string(),
            arg: Some(arg.to_string()),
        })
    } else {
        if trimmed.contains(')') || trimmed.contains(char::is_whitespace) {
            return Err(format!("rule '{trimmed}' is malformed"));
        }
        match trimmed {
            "Bash" => Ok(RuleTarget::Bash {
                prefix: None,
                exact: false,
            }),
            "PowerShell" => Ok(RuleTarget::PowerShell {
                prefix: None,
                exact: false,
            }),
            other => Ok(RuleTarget::Tool {
                name: other.to_string(),
                arg: None,
            }),
        }
    }
}

fn parse_shell_arg(arg: &str) -> std::result::Result<(Option<String>, bool), String> {
    if arg == "*" || arg == ":*" {
        return Ok((None, false));
    }
    if let Some(prefix) = arg.strip_suffix(":*") {
        let p = prefix.trim();
        return (!p.is_empty())
            .then(|| (Some(p.to_string()), false))
            .ok_or_else(|| format!("shell rule '{arg}' has an empty command prefix"));
    }
    if let Some(prefix) = arg.strip_suffix(" *") {
        let p = prefix.trim();
        return (!p.is_empty())
            .then(|| (Some(p.to_string()), false))
            .ok_or_else(|| format!("shell rule '{arg}' has an empty command prefix"));
    }
    if let Some(prefix) = arg.strip_suffix('*') {
        let p = prefix.trim();
        return (!p.is_empty())
            .then(|| (Some(p.to_string()), false))
            .ok_or_else(|| format!("shell rule '{arg}' has an empty command prefix"));
    }
    Ok((Some(arg.to_string()), true))
}

fn canonical_target_key(target: &RuleTarget) -> String {
    match target {
        RuleTarget::Bash { prefix, exact } => match (prefix, exact) {
            (None, _) => "Bash".into(),
            (Some(p), true) => format!("Bash({p})"),
            (Some(p), false) => format!("Bash({p}:*)"),
        },
        RuleTarget::PowerShell { prefix, exact } => match (prefix, exact) {
            (None, _) => "PowerShell".into(),
            (Some(p), true) => format!("PowerShell({p})"),
            (Some(p), false) => format!("PowerShell({p}:*)"),
        },
        RuleTarget::Tool { name, arg } => match arg {
            None => name.clone(),
            Some(a) => format!("{name}({a})"),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenCodeRulePlan {
    Shell { blanket_deny: bool },
    WebFetch { deny_patterns: Vec<String> },
    Direct { action: String, resource: String },
}

pub fn opencode_mcp_segment(raw: &str, preserve_wildcards: bool) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric()
                || matches!(c, '_' | '-')
                || (preserve_wildcards && matches!(c, '*' | '?'))
            {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn opencode_mcp_server_prefix(server: &str) -> String {
    format!("{}_*", opencode_mcp_segment(server, false))
}

pub fn opencode_action_for_tool(tool: &str) -> Option<String> {
    let base = tool.split_once('(').map_or(tool, |(b, _)| b).trim();
    if let Some(rest) = base.strip_prefix("mcp__") {
        return match rest.split_once("__") {
            Some((server, name)) if !server.is_empty() && !name.is_empty() => Some(format!(
                "{}_{}",
                opencode_mcp_segment(server, true),
                opencode_mcp_segment(name, true)
            )),
            _ if !rest.is_empty() => Some(format!("{}_*", opencode_mcp_segment(rest, true))),
            _ => None,
        };
    }
    let mapped = match base {
        "Read" => "read",
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => "edit",
        "Bash" | "PowerShell" => "shell",
        "Glob" => "glob",
        "Grep" => "grep",
        "WebFetch" => "webfetch",
        "WebSearch" => "websearch",
        "Agent" | "Task" => "subagent",
        "Skill" => "skill",
        _ => return None,
    };
    Some(mapped.to_string())
}

fn opencode_webfetch_domain_deny_patterns(domain_pat: &str) -> Vec<String> {
    let want = domain_pat.trim().trim_end_matches('.').to_ascii_lowercase();
    if want.is_empty() {
        return Vec::new();
    }
    if want == "*" {
        return vec!["*".into()];
    }
    let hosts: Vec<String> = if let Some(bare) = want.strip_prefix("*.") {
        vec![bare.to_string(), want]
    } else if want.contains(['*', '?']) {
        vec![want]
    } else {
        vec![want.clone(), format!("*.{want}")]
    };
    let mut out = Vec::new();
    for scheme in ["http", "https"] {
        for host in &hosts {
            out.push(format!("{scheme}://{host}"));
            out.push(format!("{scheme}://{host}/*"));
            out.push(format!("{scheme}://{host}?*"));
            out.push(format!("{scheme}://{host}:*"));
            out.push(format!("{scheme}://{host}."));
            out.push(format!("{scheme}://{host}./*"));
            out.push(format!("{scheme}://{host}.?*"));
            out.push(format!("{scheme}://{host}.:*"));
        }
    }
    out
}

fn normalize_opencode_file_resource(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(abs) = trimmed.strip_prefix("//") {
        return format!("/{abs}");
    }
    if let Some(rel) = trimmed.strip_prefix("./") {
        return rel.to_string();
    }
    if let Some(rel) = trimmed.strip_prefix('/') {
        return rel.to_string();
    }
    trimmed.to_string()
}

pub fn translate_opencode_rule(
    target: &RuleTarget,
    action: AgentRuleAction,
) -> Option<OpenCodeRulePlan> {
    match target {
        RuleTarget::Bash { prefix, .. } | RuleTarget::PowerShell { prefix, .. } => {
            Some(OpenCodeRulePlan::Shell {
                blanket_deny: action == AgentRuleAction::Deny && prefix.is_none(),
            })
        }
        RuleTarget::Tool { name, arg } => {
            if let Some(rest) = name.strip_prefix("mcp__") {
                if arg.is_some() {
                    return None;
                }
                if action == AgentRuleAction::Allow
                    && rest.split_once("__").map_or(rest, |(s, _)| s) == "*"
                {
                    return None;
                }
                return opencode_action_for_tool(name).map(|oc_action| OpenCodeRulePlan::Direct {
                    action: oc_action,
                    resource: "*".into(),
                });
            }
            if name == "WebFetch" {
                let Some(arg) = arg.as_deref() else {
                    return Some(OpenCodeRulePlan::Direct {
                        action: "webfetch".into(),
                        resource: "*".into(),
                    });
                };
                if let Some(domain_pat) = arg.strip_prefix("domain:") {
                    let deny_patterns = if action == AgentRuleAction::Deny {
                        let pats = opencode_webfetch_domain_deny_patterns(domain_pat);
                        if pats.is_empty() {
                            return None;
                        }
                        pats
                    } else if domain_pat.trim().trim_end_matches('.').is_empty() {
                        return None;
                    } else {
                        Vec::new()
                    };
                    return Some(OpenCodeRulePlan::WebFetch { deny_patterns });
                }
                let deny_patterns = (action == AgentRuleAction::Deny)
                    .then(|| vec![arg.to_string()])
                    .unwrap_or_default();
                return Some(OpenCodeRulePlan::WebFetch { deny_patterns });
            }
            let oc_action = opencode_action_for_tool(name)?;
            let resource = match arg.as_deref() {
                None => "*".into(),
                Some(a)
                    if matches!(
                        name.as_str(),
                        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit"
                    ) =>
                {
                    normalize_opencode_file_resource(a)
                }
                Some(a) => a.to_string(),
            };
            Some(OpenCodeRulePlan::Direct {
                action: oc_action,
                resource,
            })
        }
    }
}

pub fn rule_supported_on(target: &RuleTarget, harness: Harness) -> bool {
    match harness {
        Harness::Codex => matches!(target, RuleTarget::Bash { .. }),
        Harness::Claude => match target {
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
        },
        Harness::Opencode => translate_opencode_rule(target, AgentRuleAction::Deny).is_some(),
        Harness::Antigravity => match target {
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
                            | "Glob"
                            | "Grep"
                            | "WebFetch"
                            | "WebSearch"
                            | "Agent"
                            | "Task"
                    )
            }
        },
    }
}

pub fn validate_and_normalize_rules(
    rules: &[AgentRule],
    harness: Harness,
    agent_name: &str,
) -> Result<Vec<NormalizedRule>> {
    let mut by_key: BTreeMap<String, NormalizedRule> = BTreeMap::new();
    for rule in rules {
        let target = parse_rule_pattern(&rule.pattern).map_err(|reason| {
            CoreError::ChatAgentRuleUntranslatable {
                name: agent_name.to_string(),
                harness,
                pattern: rule.pattern.clone(),
                detail: format!(
                    "The agent \"{agent_name}\" has an invalid rule \"{}\": {reason}.",
                    rule.pattern
                ),
            }
        })?;
        if harness == Harness::Codex && rule.action == AgentRuleAction::Ask {
            return Err(CoreError::ChatAgentRuleUntranslatable {
                name: agent_name.to_string(),
                harness,
                pattern: rule.pattern.clone(),
                detail: "Codex can't ask before the commands this agent's rules name. Use another provider, or change those rules to Deny.".into(),
            });
        }
        if !rule_supported_on(&target, harness) {
            if matches!(rule.action, AgentRuleAction::Deny | AgentRuleAction::Ask) {
                let kind = match rule.action {
                    AgentRuleAction::Deny => "deny",
                    AgentRuleAction::Ask => "ask",
                    AgentRuleAction::Allow => unreachable!(),
                };
                return Err(CoreError::ChatAgentRuleUntranslatable {
                    name: agent_name.to_string(),
                    harness,
                    pattern: rule.pattern.clone(),
                    detail: format!(
                        "{} can't enforce the {kind} rule \"{}\" for \"{agent_name}\".",
                        harness.display_name(),
                        rule.pattern.trim()
                    ),
                });
            }
            continue;
        }
        let key = canonical_target_key(&target);
        let entry = NormalizedRule {
            action: rule.action,
            pattern: key.clone(),
            target,
        };
        match by_key.get(&key) {
            Some(existing) if action_rank(existing.action) >= action_rank(entry.action) => {}
            _ => {
                by_key.insert(key, entry);
            }
        }
    }
    let mut out: Vec<NormalizedRule> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        action_rank(b.action)
            .cmp(&action_rank(a.action))
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    Ok(out)
}

pub fn check_provider_protections(
    agent_name: &str,
    policy: &ProtectionPolicy,
    harness: Harness,
    server_os: &str,
) -> Result<Vec<NormalizedRule>> {
    check_provider_protections_for_mode(agent_name, policy, harness, None, server_os)
}

pub fn check_provider_protections_for_mode(
    agent_name: &str,
    policy: &ProtectionPolicy,
    harness: Harness,
    permission_mode: Option<PermissionMode>,
    server_os: &str,
) -> Result<Vec<NormalizedRule>> {
    let is_windows = server_os.eq_ignore_ascii_case("windows");
    if policy.network_off {
        let detail = match harness {
            Harness::Opencode | Harness::Antigravity => Some(format!(
                "{} can't keep this agent offline",
                harness.display_name()
            )),
            Harness::Claude | Harness::Codex if is_windows => Some(format!(
                "{} on Windows can't keep this agent offline",
                harness.display_name()
            )),
            Harness::Claude | Harness::Codex => None,
        };
        if let Some(detail) = detail {
            return Err(CoreError::ChatAgentProtectionUnsupported {
                name: agent_name.to_string(),
                protection: AgentProtectionKind::Network,
                harness,
                detail,
            });
        }
    }
    if policy.confined {
        let detail = match harness {
            Harness::Opencode | Harness::Antigravity => Some(format!(
                "{} can't keep this agent in the worktree",
                harness.display_name()
            )),
            Harness::Claude | Harness::Codex if is_windows => Some(format!(
                "{} on Windows can't keep this agent in the worktree",
                harness.display_name()
            )),
            Harness::Codex if !policy.network_off => Some(
                "Codex can't keep this agent in the worktree while network access is on".into(),
            ),
            Harness::Claude | Harness::Codex => None,
        };
        if let Some(detail) = detail {
            return Err(CoreError::ChatAgentProtectionUnsupported {
                name: agent_name.to_string(),
                protection: AgentProtectionKind::OutsideWorktree,
                harness,
                detail,
            });
        }
    }
    if harness == Harness::Codex
        && policy.has_sandbox()
        && permission_mode == Some(PermissionMode::Default)
    {
        return Err(CoreError::ChatAgentProtectionUnsupported {
            name: agent_name.to_string(),
            protection: AgentProtectionKind::OutsideWorktree,
            harness,
            detail: "Codex can't ask first and keep this agent's limits. Choose Accept edits, or use another provider.".into(),
        });
    }
    validate_and_normalize_rules(&policy.rules, harness, agent_name)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorkshopCapabilities {
    pub restrict_skills: bool,
    pub has_delegates: bool,
    pub has_agent_tool: bool,
}

impl WorkshopCapabilities {
    pub fn from_overlay(overlay: &AgentOverlay, has_agent_tool: bool) -> Self {
        Self {
            restrict_skills: overlay.restrict_skills == Some(true),
            has_delegates: !overlay.delegates.is_empty(),
            has_agent_tool,
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.restrict_skills && !self.has_delegates
    }
}

pub fn check_agent_limits_for_mode(
    agent_name: &str,
    policy: &ProtectionPolicy,
    caps: WorkshopCapabilities,
    harness: Harness,
    permission_mode: Option<PermissionMode>,
    server_os: &str,
) -> Result<Vec<NormalizedRule>> {
    let normalized = check_provider_protections_for_mode(
        agent_name,
        policy,
        harness,
        permission_mode,
        server_os,
    )?;
    if harness == Harness::Codex && caps.restrict_skills {
        return Err(CoreError::ChatAgentRuleUntranslatable {
            name: agent_name.to_string(),
            harness,
            pattern: "restrict_skills".into(),
            detail: format!("Codex can't restrict skills for \"{agent_name}\"."),
        });
    }
    if harness == Harness::Codex && caps.has_delegates && caps.has_agent_tool {
        return Err(CoreError::ChatAgentRuleUntranslatable {
            name: agent_name.to_string(),
            harness,
            pattern: "delegates".into(),
            detail: format!("Codex can't limit which helpers \"{agent_name}\" can delegate to."),
        });
    }
    Ok(normalized)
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
        } => {
            let without_net = ProtectionPolicy::from_overlay(overlay, true);
            match check_agent_limits_for_mode(
                agent_name,
                &without_net,
                caps,
                harness,
                permission_mode,
                server_os,
            ) {
                Ok(_) => (detail, true),
                Err(CoreError::ChatAgentProtectionUnsupported {
                    protection: AgentProtectionKind::OutsideWorktree,
                    ..
                }) => {
                    let provider = if server_os.eq_ignore_ascii_case("windows")
                        && matches!(harness, Harness::Claude | Harness::Codex)
                    {
                        format!("{} on Windows", harness.display_name())
                    } else {
                        harness.display_name().to_string()
                    };
                    (
                        format!("{provider} can't keep this agent offline or in the worktree"),
                        false,
                    )
                }
                Err(CoreError::ChatAgentRuleUntranslatable { detail, .. }) => (detail, false),
                Err(other) => (other.to_string(), false),
            }
        }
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

pub fn weaker_protection_reason(
    target: &ProtectionPolicy,
    caller: &ProtectionPolicy,
) -> Option<String> {
    if caller.network_off && !target.network_off {
        return Some("this agent has network access turned off".into());
    }
    if caller.confined && !target.confined {
        return Some("this agent must stay in its worktree".into());
    }
    let target_map: BTreeMap<String, AgentRuleAction> = target
        .rules
        .iter()
        .filter_map(|r| {
            parse_rule_pattern(&r.pattern)
                .ok()
                .map(|t| (canonical_target_key(&t), r.action))
        })
        .fold(BTreeMap::new(), |mut acc, (k, action)| {
            match acc.get(&k) {
                Some(&existing) if action_rank(existing) >= action_rank(action) => {}
                _ => {
                    acc.insert(k, action);
                }
            }
            acc
        });
    for rule in &caller.rules {
        if rule.action == AgentRuleAction::Allow {
            continue;
        }
        let Ok(parsed) = parse_rule_pattern(&rule.pattern) else {
            return Some("this agent has rules that the target does not enforce".into());
        };
        let key = canonical_target_key(&parsed);
        let covered = target_map
            .get(&key)
            .is_some_and(|&a| action_rank(a) >= action_rank(rule.action));
        if !covered {
            return Some(format!(
                "this agent has a {} rule for \"{}\" that the target does not enforce",
                rule.action.as_str(),
                rule.pattern.trim()
            ));
        }
    }
    None
}

pub fn shell_dialect_for_tool(
    harness: Option<Harness>,
    tool_name: &str,
    windows: bool,
) -> shell::ShellDialect {
    if tool_name == "PowerShell" {
        return shell::ShellDialect::PowerShell;
    }
    if !windows {
        return shell::ShellDialect::Posix;
    }
    match harness {
        Some(Harness::Claude) if tool_name == "Bash" => shell::ShellDialect::Posix,
        _ => shell::ShellDialect::PowerShell,
    }
}

pub fn evaluate_rules(
    rules: &[AgentRule],
    tool_name: &str,
    tool_input: Option<&Value>,
    cwd: &Path,
    live_mode: Option<PermissionMode>,
) -> Option<RuleVerdict> {
    evaluate_rules_for_harness(rules, tool_name, tool_input, cwd, live_mode, None)
}

pub fn evaluate_rules_for_harness(
    rules: &[AgentRule],
    tool_name: &str,
    tool_input: Option<&Value>,
    cwd: &Path,
    live_mode: Option<PermissionMode>,
    harness: Option<Harness>,
) -> Option<RuleVerdict> {
    evaluate_rules_for_harness_on_platform(
        rules,
        tool_name,
        tool_input,
        cwd,
        live_mode,
        harness,
        cfg!(windows),
    )
}

#[derive(Clone, Copy)]
struct ShellEvalContext {
    dialect: shell::ShellDialect,
    codex: bool,
    may_be_cmd: bool,
}

fn explicit_shell_override(tool_input: Option<&Value>) -> Option<(shell::ShellDialect, bool)> {
    let raw = tool_input?.get("shell")?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    match command_base_name(raw).as_str() {
        "bash" | "sh" | "zsh" | "dash" | "ksh" => Some((shell::ShellDialect::Posix, false)),
        "pwsh" | "powershell" => Some((shell::ShellDialect::PowerShell, false)),
        "cmd" => Some((shell::ShellDialect::PowerShell, true)),
        _ => None,
    }
}

pub fn evaluate_rules_for_harness_on_platform(
    rules: &[AgentRule],
    tool_name: &str,
    tool_input: Option<&Value>,
    cwd: &Path,
    live_mode: Option<PermissionMode>,
    harness: Option<Harness>,
    windows: bool,
) -> Option<RuleVerdict> {
    if rules.is_empty() {
        return None;
    }
    let parsed: Vec<(AgentRuleAction, String, RuleTarget)> = rules
        .iter()
        .filter_map(|r| {
            parse_rule_pattern(&r.pattern)
                .ok()
                .map(|target| (r.action, r.pattern.trim().to_string(), target))
        })
        .collect();
    let codex = harness == Some(Harness::Codex);
    if is_shell_tool(tool_name) {
        let (dialect, may_be_cmd) = if let Some(explicit) = explicit_shell_override(tool_input) {
            explicit
        } else {
            let dialect = shell_dialect_for_tool(harness, tool_name, windows);
            let may_be_cmd = windows && codex && dialect == shell::ShellDialect::PowerShell;
            (dialect, may_be_cmd)
        };
        return evaluate_shell_call(
            &parsed,
            tool_name,
            tool_input,
            cwd,
            live_mode,
            ShellEvalContext {
                dialect,
                codex,
                may_be_cmd,
            },
        );
    }
    for want in [
        AgentRuleAction::Deny,
        AgentRuleAction::Ask,
        AgentRuleAction::Allow,
    ] {
        let is_allow = want == AgentRuleAction::Allow;
        for (action, raw, target) in &parsed {
            if *action != want {
                continue;
            }
            if rule_matches_non_shell(target, tool_name, tool_input, cwd, is_allow) {
                return Some(match want {
                    AgentRuleAction::Deny => {
                        RuleVerdict::Deny(format!("Blocked by agent deny rule \"{raw}\"."))
                    }
                    AgentRuleAction::Ask if live_mode == Some(PermissionMode::DontAsk) => {
                        RuleVerdict::Deny(format!(
                            "Blocked by agent ask rule \"{raw}\" in Don't ask mode."
                        ))
                    }
                    AgentRuleAction::Ask if codex => RuleVerdict::Deny(format!(
                        "Blocked because Codex can't ask before agent ask rule \"{raw}\"."
                    )),
                    AgentRuleAction::Ask => {
                        RuleVerdict::Ask(format!("Approval required by agent ask rule \"{raw}\"."))
                    }
                    AgentRuleAction::Allow => RuleVerdict::Allow,
                });
            }
        }
    }
    None
}

fn target_applies_to_shell(target: &RuleTarget, tool_name: &str) -> bool {
    match target {
        RuleTarget::Bash { .. } => is_shell_tool(tool_name),
        RuleTarget::PowerShell { .. } => {
            matches!(tool_name, "PowerShell" | "Bash" | "run_command" | "shell")
        }
        RuleTarget::Tool { .. } => false,
    }
}

fn evaluate_shell_call(
    parsed: &[(AgentRuleAction, String, RuleTarget)],
    tool_name: &str,
    tool_input: Option<&Value>,
    cwd: &Path,
    live_mode: Option<PermissionMode>,
    ctx: ShellEvalContext,
) -> Option<RuleVerdict> {
    let ShellEvalContext {
        dialect,
        codex,
        may_be_cmd,
    } = ctx;
    let command = extract_shell_command(tool_input);
    let analysis =
        command.map(|cmd| shell::analyze_shell_command_for_dialect(cmd, dialect, may_be_cmd));
    let has_shell_deny_or_ask = parsed.iter().any(|(action, _, target)| {
        matches!(action, AgentRuleAction::Deny | AgentRuleAction::Ask)
            && target_applies_to_shell(target, tool_name)
    });

    for (action, raw, target) in parsed {
        if *action != AgentRuleAction::Deny {
            continue;
        }
        if shell_target_matches_any(
            target,
            tool_name,
            command,
            analysis.as_ref(),
            tool_input,
            cwd,
            dialect,
        ) {
            return Some(RuleVerdict::Deny(format!(
                "Blocked by agent deny rule \"{raw}\"."
            )));
        }
    }
    if analysis.as_ref().is_some_and(|a| a.depth_exceeded) && has_shell_deny_or_ask {
        return Some(RuleVerdict::Deny(
            "Blocked because this shell command is too deeply nested to verify against agent rules."
                .into(),
        ));
    }
    let unknown_verdict = |why: String| {
        if live_mode == Some(PermissionMode::DontAsk) {
            RuleVerdict::Deny(format!(
                "Blocked because this shell command cannot be verified against agent rules in Don't ask mode ({why})."
            ))
        } else if codex {
            RuleVerdict::Deny(format!(
                "Blocked because Codex can't ask and Hyprlayer can't tell what this command runs ({why}). Write it plainly."
            ))
        } else {
            RuleVerdict::Ask(format!(
                "Approval required because this shell command cannot be verified against agent rules ({why})."
            ))
        }
    };
    let unknown_reason = if has_shell_deny_or_ask {
        analysis.as_ref().and_then(|a| {
            if a.unknown_command {
                Some(
                    a.unknown_reason
                        .clone()
                        .unwrap_or_else(|| "the command structure could not be verified".into()),
                )
            } else {
                ambiguous_rule_arg_reason(parsed, tool_name, a, dialect).or_else(|| {
                    (dialect == shell::ShellDialect::PowerShell && !a.simple_windows_shape)
                        .then(|| {
                            command.and_then(|cmd| {
                                windows_floor_reason(parsed, tool_name, cmd, AgentRuleAction::Deny)
                            })
                        })
                        .flatten()
                })
            }
        })
    } else {
        None
    };
    if let Some(why) = unknown_reason {
        return Some(unknown_verdict(why));
    }
    for (action, raw, target) in parsed {
        if *action != AgentRuleAction::Ask {
            continue;
        }
        if shell_target_matches_any(
            target,
            tool_name,
            command,
            analysis.as_ref(),
            tool_input,
            cwd,
            dialect,
        ) {
            return Some(if live_mode == Some(PermissionMode::DontAsk) {
                RuleVerdict::Deny(format!(
                    "Blocked by agent ask rule \"{raw}\" in Don't ask mode."
                ))
            } else if codex {
                RuleVerdict::Deny(format!(
                    "Blocked because Codex can't ask before agent ask rule \"{raw}\"."
                ))
            } else {
                RuleVerdict::Ask(format!("Approval required by agent ask rule \"{raw}\"."))
            });
        }
    }
    if dialect == shell::ShellDialect::PowerShell
        && analysis.as_ref().is_some_and(|a| !a.simple_windows_shape)
        && let Some(cmd) = command
        && let Some(why) = windows_floor_reason(parsed, tool_name, cmd, AgentRuleAction::Ask)
    {
        return Some(unknown_verdict(why));
    }

    let allow_targets: Vec<&RuleTarget> = parsed
        .iter()
        .filter(|(action, _, target)| {
            *action == AgentRuleAction::Allow && target_applies_to_shell(target, tool_name)
        })
        .map(|(_, _, target)| target)
        .collect();
    if allow_targets.is_empty() {
        return None;
    }
    let analysis = analysis?;
    if analysis.commands.is_empty()
        || analysis.has_writes
        || analysis.ununderstood
        || analysis.unknown_command
        || analysis.depth_exceeded
    {
        return None;
    }
    let all_allowed = analysis.commands.iter().all(|cmd| {
        allow_targets
            .iter()
            .any(|target| analyzed_command_matches_allow(cmd, target))
    });
    all_allowed.then_some(RuleVerdict::Allow)
}

fn arg_matches_pattern(want: &str, actual: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        glob_match(&want.to_ascii_lowercase(), &actual.to_ascii_lowercase())
    } else {
        glob_match(want, actual)
    }
}

fn non_literal_can_match(
    actual: &[&str],
    lits: &[bool],
    splittable: &[bool],
    wanted: &[String],
    exact: bool,
    case_insensitive: bool,
    git_cmd: bool,
) -> bool {
    let any_non_literal = lits.iter().any(|&lit| !lit);
    if !any_non_literal {
        return false;
    }
    let any_splittable = splittable.iter().any(|&s| s);
    if !any_splittable {
        if exact && actual.len() != wanted.len() {
            return false;
        }
        if actual.len() < wanted.len() {
            return false;
        }
        for (i, want) in wanted.iter().enumerate() {
            if lits.get(i).copied() == Some(false) {
                continue;
            }
            let Some(&act) = actual.get(i) else {
                return false;
            };
            if !arg_matches_pattern(want, act, case_insensitive || (git_cmd && i == 0)) {
                return false;
            }
        }
        return lits.iter().take(wanted.len()).any(|&lit| !lit);
    }
    let m = actual.len();
    let n = wanted.len();
    let mut dp = vec![vec![false; n + 1]; m + 1];
    dp[0][0] = true;
    for i in 0..m {
        for j in 0..=n {
            if !dp[i][j] {
                continue;
            }
            let is_lit = lits.get(i).copied().unwrap_or(true);
            let is_split = splittable.get(i).copied().unwrap_or(false);
            if is_split {
                dp[i + 1][j..=n].fill(true);
            } else if j == n {
                if !exact {
                    dp[i + 1][n] = true;
                }
            } else if !is_lit
                || arg_matches_pattern(
                    &wanted[j],
                    actual[i],
                    case_insensitive || (git_cmd && j == 0),
                )
            {
                dp[i + 1][j + 1] = true;
            }
        }
    }
    dp[m][n]
}

fn strip_windows_exec_suffix(word: &str) -> &str {
    [".exe", ".cmd", ".bat", ".ps1", ".com"]
        .iter()
        .find_map(|ext| word.strip_suffix(ext))
        .unwrap_or(word)
}

fn floor_prog_base(word: &str) -> &str {
    if word.ends_with('/') || word.ends_with('\\') {
        return "";
    }
    let tail = word.rsplit(['/', '\\']).next().unwrap_or(word);
    strip_windows_exec_suffix(tail)
}

fn extract_floor_segments(raw: &str, split_quotes: bool) -> Vec<Vec<String>> {
    let mut segs: Vec<Vec<String>> = Vec::new();
    let mut cur_seg: Vec<String> = Vec::new();
    let mut cur_word = String::new();
    let flush_word = |cur_word: &mut String, cur_seg: &mut Vec<String>| {
        if !cur_word.is_empty() {
            cur_seg.push(std::mem::take(cur_word));
        }
    };
    let flush_seg =
        |cur_word: &mut String, cur_seg: &mut Vec<String>, segs: &mut Vec<Vec<String>>| {
            flush_word(cur_word, cur_seg);
            if !cur_seg.is_empty() {
                segs.push(std::mem::take(cur_seg));
            }
        };
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' | '^' => {}
            '|' | ';' | '&' | '\n' | '\r' | '{' | '}' | '(' | ')' => {
                flush_seg(&mut cur_word, &mut cur_seg, &mut segs);
            }
            '<' if chars.peek() == Some(&'#') => {
                chars.next();
                flush_word(&mut cur_word, &mut cur_seg);
            }
            '#' if chars.peek() == Some(&'>') => {
                chars.next();
                flush_word(&mut cur_word, &mut cur_seg);
            }
            '#' => flush_word(&mut cur_word, &mut cur_seg),
            '"' | '\'' | '\u{2018}'..='\u{201f}' | '\u{2032}'..='\u{2037}' => {
                if split_quotes {
                    flush_word(&mut cur_word, &mut cur_seg);
                }
            }
            '\u{2013}'..='\u{2015}' | '\u{2212}' => cur_word.push('-'),
            c if c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | '\\' | ':' | '=' | '*') =>
            {
                cur_word.push(c.to_ascii_lowercase());
            }
            _ => flush_word(&mut cur_word, &mut cur_seg),
        }
    }
    flush_seg(&mut cur_word, &mut cur_seg, &mut segs);
    segs
}

fn floor_segment_matches_args(args: &[String], want_args: &[String]) -> bool {
    if want_args.is_empty() {
        return true;
    }
    let m = args.len();
    let mut positions = vec![false; m + 1];
    positions[0] = true;
    for want in want_args {
        let mut next = vec![false; m + 1];
        let mut reachable = positions;
        for p in 0..m {
            if !reachable[p] {
                continue;
            }
            if glob_match(want, &args[p]) {
                next[p + 1] = true;
            }
            if args[p].starts_with('-') {
                reachable[p + 1] = true;
                if args[p] != "--" && !args[p].contains('=') && p + 2 <= m {
                    reachable[p + 2] = true;
                }
            }
        }
        if !next.iter().any(|&v| v) {
            return false;
        }
        positions = next;
    }
    true
}

fn floor_segments_match(segs: &[Vec<String>], want_base: &str, want_args: &[String]) -> bool {
    for seg in segs {
        for (start, word) in seg.iter().enumerate() {
            if floor_prog_base(word) == want_base
                && floor_segment_matches_args(&seg[start + 1..], want_args)
            {
                return true;
            }
        }
    }
    false
}

fn windows_floor_reason(
    parsed: &[(AgentRuleAction, String, RuleTarget)],
    tool_name: &str,
    command: &str,
    want_action: AgentRuleAction,
) -> Option<String> {
    let joined_segs = extract_floor_segments(command, false);
    let split_segs = extract_floor_segments(command, true);
    for (action, raw, target) in parsed {
        if *action != want_action || !target_applies_to_shell(target, tool_name) {
            continue;
        }
        let prefix = match target {
            RuleTarget::Bash { prefix, .. } | RuleTarget::PowerShell { prefix, .. } => {
                prefix.as_deref()
            }
            RuleTarget::Tool { .. } => None,
        };
        let Some(prefix) = prefix else {
            continue;
        };
        let rule_words: Vec<String> = extract_floor_segments(prefix, false)
            .into_iter()
            .flatten()
            .collect();
        let Some((want_prog, want_args)) = rule_words.split_first() else {
            continue;
        };
        let want_base = floor_prog_base(want_prog);
        if want_base.is_empty() {
            continue;
        }
        if floor_segments_match(&joined_segs, want_base, want_args)
            || floor_segments_match(&split_segs, want_base, want_args)
        {
            return Some(format!(
                "raw command text contains terms matching rule \"{raw}\" in a non-plain command"
            ));
        }
    }
    None
}

pub fn evaluate_windows_floor(rules: &[AgentRule], command: &str) -> Option<String> {
    let parsed: Vec<(AgentRuleAction, String, RuleTarget)> = rules
        .iter()
        .filter_map(|r| {
            parse_rule_pattern(&r.pattern)
                .ok()
                .map(|target| (r.action, r.pattern.trim().to_string(), target))
        })
        .collect();
    windows_floor_reason(&parsed, "PowerShell", command, AgentRuleAction::Deny)
        .or_else(|| windows_floor_reason(&parsed, "PowerShell", command, AgentRuleAction::Ask))
}

fn ambiguous_for_slice(
    arg_slice: &[&str],
    lits: &[bool],
    split: &[bool],
    want_base: &str,
    want_args: &[String],
    exact: bool,
    case_insensitive: bool,
) -> bool {
    let (check_args, check_lits, check_split): (&[&str], &[bool], &[bool]) = if want_base == "git" {
        let Some(sub) = git_subcommand(arg_slice) else {
            return false;
        };
        let Some(pos) = arg_slice.iter().position(|&a| a == sub) else {
            return false;
        };
        (&arg_slice[pos..], &lits[pos..], &split[pos..])
    } else {
        (arg_slice, lits, split)
    };
    non_literal_can_match(
        check_args,
        check_lits,
        check_split,
        want_args,
        exact,
        case_insensitive,
        want_base == "git",
    )
}

fn ambiguous_rule_arg_reason(
    parsed: &[(AgentRuleAction, String, RuleTarget)],
    tool_name: &str,
    analysis: &shell::CommandAnalysis,
    dialect: shell::ShellDialect,
) -> Option<String> {
    let case_insensitive = dialect == shell::ShellDialect::PowerShell;
    for (action, _, target) in parsed {
        if !matches!(action, AgentRuleAction::Deny | AgentRuleAction::Ask)
            || !target_applies_to_shell(target, tool_name)
        {
            continue;
        }
        let (prefix, exact) = match target {
            RuleTarget::Bash { prefix, exact } | RuleTarget::PowerShell { prefix, exact } => {
                (prefix.as_deref(), *exact)
            }
            RuleTarget::Tool { .. } => (None, false),
        };
        let Some(prefix) = prefix else {
            continue;
        };
        let want_words = parse_rule_prefix_words(prefix);
        let Some((want_prog, want_args)) = want_words.split_first() else {
            continue;
        };
        if want_args.is_empty() {
            continue;
        }
        let want_base = command_base_name(want_prog);
        for cmd in &analysis.commands {
            if command_base_name(&cmd.program) != want_base {
                continue;
            }
            if cmd.has_splat {
                return Some(format!("splatted arguments to `{}`", cmd.program));
            }
            let arg_slice: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
            let mut matched = ambiguous_for_slice(
                &arg_slice,
                &cmd.plain_args_literal,
                &cmd.plain_args_splittable,
                &want_base,
                want_args,
                exact,
                case_insensitive,
            );
            if !matched
                && case_insensitive
                && let Some(pos) = arg_slice.iter().position(|&a| a == "--")
            {
                let mut s_args = arg_slice.clone();
                let mut s_lits = cmd.plain_args_literal.clone();
                let mut s_split = cmd.plain_args_splittable.clone();
                s_args.remove(pos);
                s_lits.remove(pos);
                s_split.remove(pos);
                matched = ambiguous_for_slice(
                    &s_args,
                    &s_lits,
                    &s_split,
                    &want_base,
                    want_args,
                    exact,
                    case_insensitive,
                );
            }
            if matched {
                return Some(format!("a non-literal argument to `{}`", cmd.program));
            }
        }
    }
    None
}

fn shell_target_matches_any(
    target: &RuleTarget,
    tool_name: &str,
    command: Option<&str>,
    analysis: Option<&shell::CommandAnalysis>,
    tool_input: Option<&Value>,
    cwd: &Path,
    dialect: shell::ShellDialect,
) -> bool {
    let case_insensitive = dialect == shell::ShellDialect::PowerShell;
    match target {
        RuleTarget::Bash { prefix, exact } => {
            if !is_shell_tool(tool_name) {
                return false;
            }
            let Some(prefix) = prefix.as_deref() else {
                return true;
            };
            let Some(command) = command else {
                return false;
            };
            match analysis {
                Some(a) => a.commands.iter().any(|cmd| {
                    single_command_matches(
                        &cmd.program,
                        &cmd.args,
                        prefix,
                        *exact,
                        case_insensitive,
                    )
                }),
                None => shell_command_matches(command, prefix, *exact),
            }
        }
        RuleTarget::PowerShell { prefix, exact } => {
            if !matches!(tool_name, "PowerShell" | "Bash" | "run_command" | "shell") {
                return false;
            }
            let Some(prefix) = prefix.as_deref() else {
                return true;
            };
            let Some(command) = command else {
                return false;
            };
            match analysis {
                Some(a) => a.commands.iter().any(|cmd| {
                    single_command_matches(
                        &cmd.program,
                        &cmd.args,
                        prefix,
                        *exact,
                        case_insensitive,
                    )
                }),
                None => shell_command_matches(command, prefix, *exact),
            }
        }
        RuleTarget::Tool { .. } => {
            rule_matches_non_shell(target, tool_name, tool_input, cwd, false)
        }
    }
}

fn analyzed_command_matches_allow(cmd: &shell::AnalyzedCommand, target: &RuleTarget) -> bool {
    if !cmd.plain_for_allow {
        return false;
    }
    match target {
        RuleTarget::Bash { prefix, exact } | RuleTarget::PowerShell { prefix, exact } => {
            match prefix.as_deref() {
                None => true,
                Some(prefix) => single_command_matches_allow(
                    &cmd.program,
                    &cmd.args,
                    &cmd.plain_args_literal,
                    prefix,
                    *exact,
                ),
            }
        }
        RuleTarget::Tool { .. } => false,
    }
}

fn single_command_matches_allow(
    program: &str,
    args: &[String],
    args_literal: &[bool],
    prefix: &str,
    exact: bool,
) -> bool {
    let want_words = parse_rule_prefix_words(prefix);
    let Some((want_prog, want_args)) = want_words.split_first() else {
        return false;
    };
    let rule_names_path = want_prog.contains('/') || want_prog.contains('\\');
    if rule_names_path {
        if program != want_prog {
            return false;
        }
    } else if program.contains('/') || program.contains('\\') || program != want_prog {
        return false;
    }
    if exact && args.len() != want_args.len() {
        return false;
    }
    if args.len() < want_args.len() {
        return false;
    }
    want_args
        .iter()
        .enumerate()
        .all(|(i, want)| args_literal.get(i).copied() == Some(true) && glob_match(want, &args[i]))
}

fn parse_rule_prefix_words(prefix: &str) -> Vec<String> {
    shell::parse(prefix)
        .0
        .into_iter()
        .find_map(|item| match item.command {
            shell::Command::Simple(simple) => Some(
                simple
                    .words
                    .into_iter()
                    .map(|w| w.literal().unwrap_or(w.text))
                    .collect::<Vec<_>>(),
            ),
            shell::Command::Subshell(_) => None,
        })
        .unwrap_or_else(|| prefix.split_whitespace().map(str::to_string).collect())
}

fn rule_matches_non_shell(
    target: &RuleTarget,
    tool_name: &str,
    tool_input: Option<&Value>,
    cwd: &Path,
    is_allow: bool,
) -> bool {
    match target {
        RuleTarget::Tool { name, arg } => {
            if !tool_name_matches(name, tool_name, tool_input) {
                return false;
            }
            let Some(arg) = arg.as_deref() else {
                return true;
            };
            tool_arg_matches(name, arg, tool_input, cwd, is_allow)
        }
        RuleTarget::Bash { .. } | RuleTarget::PowerShell { .. } => false,
    }
}

pub fn evaluate_shell_rules(
    rules: &[AgentRule],
    command: &str,
    live_mode: Option<PermissionMode>,
) -> Option<RuleVerdict> {
    let input = serde_json::json!({ "command": command });
    evaluate_rules(rules, "Bash", Some(&input), Path::new("."), live_mode)
}

pub fn evaluate_shell_rules_in_dialect(
    rules: &[AgentRule],
    command: &str,
    live_mode: Option<PermissionMode>,
    dialect: shell::ShellDialect,
) -> Option<RuleVerdict> {
    if rules.is_empty() {
        return None;
    }
    let parsed: Vec<(AgentRuleAction, String, RuleTarget)> = rules
        .iter()
        .filter_map(|r| {
            parse_rule_pattern(&r.pattern)
                .ok()
                .map(|target| (r.action, r.pattern.trim().to_string(), target))
        })
        .collect();
    let input = serde_json::json!({ "command": command });
    evaluate_shell_call(
        &parsed,
        "Bash",
        Some(&input),
        Path::new("."),
        live_mode,
        ShellEvalContext {
            dialect,
            codex: false,
            may_be_cmd: false,
        },
    )
}

fn is_shell_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "Bash" | "PowerShell" | "run_command" | "shell" | "exec_command"
    )
}

fn extract_shell_command(tool_input: Option<&Value>) -> Option<&str> {
    let input = tool_input?;
    ["command", "CommandLine", "cmd", "script"]
        .iter()
        .find_map(|key| input.get(key)?.as_str())
        .filter(|s| !s.trim().is_empty())
}

fn single_command_matches(
    program: &str,
    args: &[String],
    prefix: &str,
    exact: bool,
    case_insensitive: bool,
) -> bool {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    single_command_refs_matches(program, &refs, prefix, exact, case_insensitive)
}

fn single_command_refs_matches_once(
    program: &str,
    args: &[&str],
    prefix: &str,
    exact: bool,
    case_insensitive: bool,
) -> bool {
    let want_words = parse_rule_prefix_words(prefix);
    let Some((want_prog, want_args)) = want_words.split_first() else {
        return false;
    };
    let want_base = command_base_name(want_prog);
    let base = command_base_name(program);
    if base != want_base {
        return false;
    }
    if want_args.is_empty() {
        return !exact || args.is_empty();
    }
    if want_base == "git" {
        let Some(sub) = git_subcommand(args) else {
            return false;
        };
        if !sub.eq_ignore_ascii_case(&want_args[0]) {
            return false;
        }
        let Some(pos) = args.iter().position(|&a| a == sub) else {
            return false;
        };
        let tail = &args[pos + 1..];
        return tail_matches(tail, &want_args[1..], exact, case_insensitive);
    }
    tail_matches(args, want_args, exact, case_insensitive)
}

fn single_command_refs_matches(
    program: &str,
    args: &[&str],
    prefix: &str,
    exact: bool,
    case_insensitive: bool,
) -> bool {
    if single_command_refs_matches_once(program, args, prefix, exact, case_insensitive) {
        return true;
    }
    if case_insensitive && let Some(pos) = args.iter().position(|&a| a == "--") {
        let mut stripped = Vec::with_capacity(args.len() - 1);
        stripped.extend_from_slice(&args[..pos]);
        stripped.extend_from_slice(&args[pos + 1..]);
        return single_command_refs_matches_once(
            program,
            &stripped,
            prefix,
            exact,
            case_insensitive,
        );
    }
    false
}

pub fn shell_command_matches(command: &str, prefix: &str, exact: bool) -> bool {
    shell::walk_commands(command, &mut |program, args| {
        single_command_refs_matches(program, args, prefix, exact, cfg!(windows)).then_some(())
    })
    .is_some()
}

fn tail_matches(actual: &[&str], wanted: &[String], exact: bool, case_insensitive: bool) -> bool {
    if exact && actual.len() != wanted.len() {
        return false;
    }
    if actual.len() < wanted.len() {
        return false;
    }
    wanted.iter().zip(actual.iter()).all(|(w, a)| {
        if case_insensitive {
            glob_match(&w.to_ascii_lowercase(), &a.to_ascii_lowercase())
        } else {
            glob_match(w, a)
        }
    })
}

fn tool_name_matches(rule_tool: &str, call_tool: &str, tool_input: Option<&Value>) -> bool {
    if rule_tool == call_tool {
        return true;
    }
    if let Some(prefix) = rule_tool.strip_suffix('*')
        && call_tool.starts_with(prefix)
    {
        return true;
    }
    if rule_tool.starts_with("mcp__")
        && call_tool
            .strip_prefix(rule_tool)
            .is_some_and(|rest| rest.starts_with("__"))
    {
        return true;
    }
    if rule_tool.starts_with("mcp__")
        && call_tool == "call_mcp_tool"
        && let Some(input) = tool_input
    {
        let server = ["ServerName", "server_name", "serverName"]
            .iter()
            .find_map(|k| input.get(k)?.as_str());
        let tool = ["ToolName", "tool_name", "toolName"]
            .iter()
            .find_map(|k| input.get(k)?.as_str());
        if let (Some(s), Some(t)) = (server, tool) {
            let full = format!("mcp__{s}__{t}");
            return glob_match(rule_tool, &full)
                || full
                    .strip_prefix(rule_tool)
                    .is_some_and(|rest| rest.starts_with("__"));
        }
    }
    let canonical = canonical_tool_category(call_tool);
    canonical.is_some_and(|cat| {
        rule_tool == cat
            || (cat == "Agent" && rule_tool == "Task")
            || (cat == "Bash" && rule_tool == "PowerShell")
    })
}

fn canonical_tool_category(call_tool: &str) -> Option<&'static str> {
    match call_tool {
        "Read" | "read" | "read_file" | "view_file" | "view_file_outline" | "view_code_item"
        | "list_dir" => Some("Read"),
        "Write" | "write_file" | "write_to_file" => Some("Write"),
        "Edit"
        | "MultiEdit"
        | "edit"
        | "edit_file"
        | "replace_file_content"
        | "multi_replace_file_content" => Some("Edit"),
        "NotebookEdit" | "notebook_edit" | "edit_notebook" => Some("NotebookEdit"),
        "Glob" | "glob" | "find_by_name" => Some("Glob"),
        "Grep" | "grep" | "grep_search" => Some("Grep"),
        "Bash" | "PowerShell" | "shell" | "run_command" | "exec_command" => Some("Bash"),
        "WebFetch" | "webfetch" | "read_url_content" => Some("WebFetch"),
        "WebSearch" | "websearch" | "search_web" => Some("WebSearch"),
        "Agent" | "Task" | "task" | "invoke_subagent" => Some("Agent"),
        "Skill" | "skill" => Some("Skill"),
        _ => None,
    }
}

fn tool_arg_matches(
    rule_tool: &str,
    pattern: &str,
    tool_input: Option<&Value>,
    cwd: &Path,
    is_allow: bool,
) -> bool {
    let Some(input) = tool_input else {
        return false;
    };
    match rule_tool {
        "Agent" | "Task" => input
            .get("subagent_type")
            .or_else(|| input.get("TypeName"))
            .and_then(Value::as_str)
            .is_some_and(|v| glob_match(pattern, v.trim())),
        "Skill" => input
            .get("skill")
            .or_else(|| input.get("name"))
            .and_then(Value::as_str)
            .is_some_and(|v| {
                let norm = v.trim().trim_start_matches('/');
                glob_match(pattern.trim_start_matches('/'), norm)
            }),
        "WebFetch" => input
            .get("url")
            .or_else(|| input.get("Url"))
            .and_then(Value::as_str)
            .is_some_and(|url| webfetch_matches(pattern, url, is_allow)),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "Glob" | "Grep" => {
            let mut paths = extract_file_paths(input);
            if matches!(rule_tool, "Glob" | "Grep") {
                for key in ["pattern", "Pattern", "glob"] {
                    if let Some(s) = input.get(key).and_then(Value::as_str)
                        && !s.is_empty()
                    {
                        paths.push(s.to_string());
                    }
                }
            }
            let pat_norm = normalize_pattern_path(pattern);
            paths.iter().any(|raw| {
                let raw_norm = normalize_pattern_path(raw);
                if glob_match(&pat_norm, &raw_norm) {
                    return true;
                }
                let joined = if is_any_os_absolute(&raw_norm) {
                    PathBuf::from(&raw_norm)
                } else {
                    cwd.join(&raw_norm)
                };
                let resolved = resolve_path_strict(&joined);
                let resolved_str = normalize_pattern_path(&resolved.to_string_lossy());
                let pat_path = if is_any_os_absolute(&pat_norm) {
                    resolve_path_strict(Path::new(&pat_norm))
                } else {
                    resolve_path_strict(&cwd.join(&pat_norm))
                };
                let pat_str = normalize_pattern_path(&pat_path.to_string_lossy());
                glob_match(&pat_str, &resolved_str)
            })
        }
        _ => false,
    }
}

fn normalize_pattern_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let lower = bytes[0].to_ascii_lowercase() as char;
        s.replace_range(0..1, &lower.to_string());
    }
    s
}

fn is_any_os_absolute(norm: &str) -> bool {
    let bytes = norm.as_bytes();
    norm.starts_with('/')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'/')
}

fn webfetch_matches(pattern: &str, raw_url: &str, is_allow: bool) -> bool {
    let trimmed_url = raw_url.trim();
    if let Some(domain_pat) = pattern.strip_prefix("domain:") {
        let want = domain_pat.trim().trim_end_matches('.').to_ascii_lowercase();
        if want.is_empty() {
            return false;
        }
        return match parse_url_host(trimmed_url) {
            Some(host) => host_matches_domain(&host, &want),
            None => {
                if is_allow {
                    false
                } else {
                    let lower = trimmed_url.to_ascii_lowercase();
                    glob_match(&want, &lower) || lower.contains(&want)
                }
            }
        };
    }
    glob_match(pattern, trimmed_url)
}

fn host_matches_domain(host: &str, want: &str) -> bool {
    if let Some(wild) = want.strip_prefix("*.") {
        return host == wild
            || host
                .strip_suffix(wild)
                .is_some_and(|prefix| prefix.ends_with('.'));
    }
    if want.contains('*') || want.contains('?') {
        return glob_match(want, host);
    }
    host == want
        || host
            .strip_suffix(want)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

pub fn parse_url_host(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, after_scheme) = raw.split_once("://")?;
    let mut scheme_chars = scheme.chars();
    let first = scheme_chars.next()?;
    if !first.is_ascii_alphabetic()
        || !scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() {
        return None;
    }
    let hostport = match authority.rsplit_once('@') {
        Some((user, rest)) => {
            if user.is_empty() || rest.is_empty() {
                return None;
            }
            rest
        }
        None => authority,
    };
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        if addr.is_empty()
            || !addr
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        {
            return None;
        }
        if !tail.is_empty() {
            let port = tail.strip_prefix(':')?;
            if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
        }
        addr
    } else {
        let (h, port) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        };
        if let Some(p) = port
            && (p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
        {
            return None;
        }
        h
    };
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.contains("..")
        || !normalized
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return None;
    }
    Some(normalized)
}

pub fn extract_file_paths(input: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for key in [
        "file_path",
        "notebook_path",
        "path",
        "Path",
        "TargetFile",
        "AbsolutePath",
    ] {
        if let Some(s) = input.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            out.push(s.to_string());
        }
    }
    if let Some(edits) = input.get("edits").and_then(Value::as_array) {
        for edit in edits {
            if let Some(s) = edit.get("file_path").and_then(Value::as_str)
                && !s.is_empty()
            {
                out.push(s.to_string());
            }
        }
    }
    out
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn resolve_path_strict(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                // WHY: unix evaluates `..` from a symlink's target before walking up.
                if let Some(real) = cfg!(unix)
                    .then(|| dunce::canonicalize(&normal).ok())
                    .flatten()
                {
                    normal = real;
                }
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other),
        }
    }
    let mut missing = Vec::new();
    let mut base = normal.as_path();
    loop {
        if let Ok(real) = dunce::canonicalize(base) {
            return missing.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                base = parent;
            }
            _ => return normal,
        }
    }
}

pub fn path_within_roots(target: &str, cwd: &Path, roots: &[PathBuf]) -> bool {
    let raw = Path::new(target);
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        cwd.join(raw)
    };
    let resolved = resolve_path_strict(&joined);
    roots.iter().any(|root| {
        let root_resolved = resolve_path_strict(root);
        path_starts_with_os(&resolved, &root_resolved)
    })
}

fn path_starts_with_os(path: &Path, root: &Path) -> bool {
    if path.starts_with(root) {
        return true;
    }
    if cfg!(any(target_os = "macos", windows)) {
        let p = path.to_string_lossy().to_ascii_lowercase();
        let r = root.to_string_lossy().to_ascii_lowercase();
        let r_trimmed = r.trim_end_matches(['/', '\\']);
        if p == r_trimmed {
            return true;
        }
        let sep = if cfg!(windows) { '\\' } else { '/' };
        return p
            .strip_prefix(r_trimmed)
            .is_some_and(|rest| rest.starts_with(sep) || rest.starts_with('/'));
    }
    false
}

pub fn claude_protected_settings_paths(claude_config_dir: &Path, worktree: &Path) -> Vec<PathBuf> {
    let dir = resolve_path_strict(claude_config_dir);
    let wt = resolve_path_strict(worktree);
    let mut out = vec![
        dir.clone(),
        dir.join("settings.json"),
        dir.join("settings.local.json"),
        wt.join(".claude").join("settings.json"),
        wt.join(".claude").join("settings.local.json"),
    ];
    for managed in managed_claude_settings_paths() {
        out.push(resolve_path_strict(&managed));
    }
    out
}

fn managed_claude_settings_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from(
            "/Library/Application Support/ClaudeCode/managed-settings.json",
        )]
    }
    #[cfg(target_os = "linux")]
    {
        vec![PathBuf::from("/etc/claude-code/managed-settings.json")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

pub fn claude_rule_matches_tool(raw: &str, tool_name: &str) -> bool {
    let base = raw.split_once('(').map_or(raw, |(tool, _)| tool).trim();
    if base.is_empty() {
        return false;
    }
    if base == tool_name || glob_match(base, tool_name) {
        return true;
    }
    tool_name
        .strip_prefix(base)
        .is_some_and(|rest| rest.starts_with("__"))
}

pub fn claude_settings_ask_or_deny_tool(
    claude_config_dir: Option<&Path>,
    cwd: &Path,
    managed_files: &[PathBuf],
    tool_name: &str,
) -> bool {
    let wt = resolve_path_strict(cwd);
    let mut paths = Vec::new();
    if let Some(dir) = claude_config_dir {
        push_unique_path(&mut paths, dir.join("settings.json"));
        push_unique_path(&mut paths, dir.join("settings.local.json"));
    }
    for managed in managed_files {
        push_unique_path(&mut paths, managed.clone());
        if let Some(parent) = managed.parent() {
            let drop_in_dir = parent.join("managed-settings.d");
            if let Some(drop_ins) = collect_managed_drop_in_files(&drop_in_dir) {
                for file in drop_ins {
                    push_unique_path(&mut paths, file);
                }
            } else {
                return true;
            }
        }
    }
    push_unique_path(&mut paths, wt.join(".claude").join("settings.json"));
    push_unique_path(&mut paths, wt.join(".claude").join("settings.local.json"));
    if let Some(repo_root) = find_git_root(&wt) {
        push_unique_path(&mut paths, repo_root.join(".claude").join("settings.json"));
        push_unique_path(
            &mut paths,
            repo_root.join(".claude").join("settings.local.json"),
        );
        if let Some(main_checkout) = linked_worktree_main_checkout(&repo_root) {
            push_unique_path(
                &mut paths,
                main_checkout.join(".claude").join("settings.json"),
            );
            push_unique_path(
                &mut paths,
                main_checkout.join(".claude").join("settings.local.json"),
            );
        }
    }
    paths
        .iter()
        .any(|path| claude_settings_file_asks_or_denies(path, tool_name))
}

fn collect_managed_drop_in_files(dir: &Path) -> Option<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut files = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return None;
        };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            files.push(path);
        }
    }
    files.sort();
    Some(files)
}

fn find_git_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .map(Path::to_path_buf)
}

fn linked_worktree_main_checkout(repo_root: &Path) -> Option<PathBuf> {
    let dot_git = repo_root.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let git_dir = read_gitdir_file(&dot_git, repo_root)?;
    let common = resolve_git_common_dir(&git_dir)?;
    (common.file_name().and_then(|n| n.to_str()) == Some(".git"))
        .then(|| common.parent().map(Path::to_path_buf))
        .flatten()
}

fn claude_settings_file_asks_or_denies(path: &Path, tool_name: &str) -> bool {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return true;
    };
    let Some(root) = parsed.as_object() else {
        return true;
    };
    let Some(perm_val) = root.get("permissions").filter(|v| !v.is_null()) else {
        return false;
    };
    let Some(perms) = perm_val.as_object() else {
        return true;
    };
    for key in ["deny", "ask"] {
        let Some(val) = perms.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(entries) = val.as_array() else {
            return true;
        };
        if entries
            .iter()
            .filter_map(Value::as_str)
            .any(|rule| claude_rule_matches_tool(rule, tool_name))
        {
            return true;
        }
    }
    false
}

pub fn check_claude_sandbox_settings(
    claude_config_dir: &Path,
    worktree: &Path,
    policy: &ProtectionPolicy,
) -> Result<()> {
    if !policy.has_sandbox() {
        return Ok(());
    }
    let wt = resolve_path_strict(worktree);
    let user_settings = claude_config_dir.join("settings.json");
    check_one_claude_settings_file(&user_settings, &wt, policy, "Your Claude settings")?;
    for managed in managed_claude_settings_paths() {
        check_one_claude_settings_file(&managed, &wt, policy, "Managed Claude settings")?;
    }
    check_one_claude_settings_file(
        &wt.join(".claude").join("settings.json"),
        &wt,
        policy,
        "This project's .claude/settings.json",
    )?;
    check_one_claude_settings_file(
        &wt.join(".claude").join("settings.local.json"),
        &wt,
        policy,
        "This project's .claude/settings.local.json",
    )?;
    Ok(())
}

fn check_one_claude_settings_file(
    path: &Path,
    worktree: &Path,
    policy: &ProtectionPolicy,
    label: &str,
) -> Result<()> {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            return Err(CoreError::ChatAgentClaudeSettingsConflict {
                detail: format!("{label} could not be read, so this protected chat did not start."),
            });
        }
    };
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|_| CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} could not be parsed, so this protected chat did not start."),
        })?;
    let Some(root) = parsed.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} is not a JSON object, so this protected chat did not start."),
        });
    };
    if let Some(sandbox_val) = root.get("sandbox")
        && !sandbox_val.is_null()
    {
        let Some(sandbox) = sandbox_val.as_object() else {
            return Err(CoreError::ChatAgentClaudeSettingsConflict {
                detail: format!(
                    "{label} has a sandbox setting Hyprlayer doesn't recognize, so this protected chat did not start."
                ),
            });
        };
        check_sandbox_object(sandbox, policy, label)?;
    }
    if policy.confined
        && let Some(perm_val) = root.get("permissions")
        && !perm_val.is_null()
    {
        check_claude_permissions_for_confinement(perm_val, worktree, label)?;
    }
    Ok(())
}

fn check_claude_permissions_for_confinement(
    value: &Value,
    worktree: &Path,
    label: &str,
) -> Result<()> {
    let Some(perms) = value.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!(
                "{label} has a permissions setting Hyprlayer doesn't recognize, so this protected chat did not start."
            ),
        });
    };
    if let Some(add_dirs) = perms.get("additionalDirectories")
        && !is_empty_array(add_dirs)
    {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!(
                "{label} set permissions.additionalDirectories, which lets commands reach outside the worktree."
            ),
        });
    }
    if let Some(allow_val) = perms.get("allow")
        && !allow_val.is_null()
    {
        let Some(entries) = allow_val.as_array() else {
            return Err(CoreError::ChatAgentClaudeSettingsConflict {
                detail: format!(
                    "{label} set permissions.allow in a format Hyprlayer doesn't recognize."
                ),
            });
        };
        for entry in entries {
            let Some(rule) = entry.as_str() else {
                continue;
            };
            if claude_file_rule_opens_outside(rule, worktree) {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set permissions.allow rule \"{rule}\", which lets commands reach outside the worktree."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn claude_file_rule_opens_outside(rule: &str, worktree: &Path) -> bool {
    let trimmed = rule.trim();
    let Some((tool, rest)) = trimmed.split_once('(') else {
        return false;
    };
    let Some(arg) = rest.strip_suffix(')').map(str::trim) else {
        return false;
    };
    if !matches!(
        tool.trim(),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Read"
    ) || arg.is_empty()
    {
        return false;
    }
    if arg.starts_with('~') {
        return true;
    }
    let clean = arg
        .split(['*', '?'])
        .next()
        .unwrap_or(arg)
        .trim_end_matches('/');
    let resolved = if let Some(abs) = arg.strip_prefix("//") {
        let abs_clean = abs
            .split(['*', '?'])
            .next()
            .unwrap_or(abs)
            .trim_end_matches('/');
        resolve_path_strict(Path::new(&format!("/{abs_clean}")))
    } else if let Some(rel) = clean.strip_prefix('/') {
        resolve_path_strict(&worktree.join(rel))
    } else {
        resolve_path_strict(&worktree.join(clean))
    };
    !path_starts_with_os(&resolved, worktree)
}

fn check_sandbox_object(
    sandbox: &Map<String, Value>,
    policy: &ProtectionPolicy,
    label: &str,
) -> Result<()> {
    for (key, value) in sandbox {
        match key.as_str() {
            "enabled" => {
                if value.as_bool() == Some(false) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} turn the sandbox off."),
                    });
                }
            }
            "failIfUnavailable" => {
                if value.as_bool() == Some(false) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow commands to run without a sandbox."),
                    });
                }
            }
            "allowUnsandboxedCommands" => {
                if value.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow unsandboxed commands."),
                    });
                }
            }
            "autoAllowBashIfSandboxed" => {}
            "excludedCommands" => {
                if !is_empty_array(value) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} exclude commands from the sandbox."),
                    });
                }
            }
            "enableWeakerNestedSandbox" => {
                if value.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow a weaker sandbox."),
                    });
                }
            }
            "enableWeakerNetworkIsolation" => {
                if policy.network_off && value.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "network" => check_sandbox_network(value, policy, label)?,
            "filesystem" => check_sandbox_filesystem(value, policy, label)?,
            "credentials" => {}
            _ => {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set a sandbox option (\"{key}\") Hyprlayer doesn't recognize."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn check_sandbox_network(value: &Value, policy: &ProtectionPolicy, label: &str) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let Some(net) = value.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} set a sandbox network option Hyprlayer doesn't recognize."),
        });
    };
    for (key, val) in net {
        match key.as_str() {
            "allowedDomains" => {
                if policy.network_off && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "strictAllowlist" => {
                if policy.network_off && val.as_bool() == Some(false) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "allowLocalBinding" => {
                if policy.network_off && val.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands use the network."),
                    });
                }
            }
            "allowAllUnixSockets" => {
                if policy.has_sandbox() && val.as_bool() == Some(true) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands reach local sockets."),
                    });
                }
            }
            "allowUnixSockets" => {
                if policy.has_sandbox() && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} let commands reach local sockets."),
                    });
                }
            }
            "httpProxyPort" | "socksProxyPort" => {
                if policy.network_off && !val.is_null() {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} configure a sandbox network proxy."),
                    });
                }
            }
            "deniedDomains" => {}
            _ => {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set a sandbox network option (\"{key}\") Hyprlayer doesn't recognize."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn check_sandbox_filesystem(value: &Value, policy: &ProtectionPolicy, label: &str) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let Some(fs) = value.as_object() else {
        return Err(CoreError::ChatAgentClaudeSettingsConflict {
            detail: format!("{label} set a sandbox filesystem option Hyprlayer doesn't recognize."),
        });
    };
    for (key, val) in fs {
        match key.as_str() {
            "allowWrite" => {
                if policy.confined && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow commands to write outside the worktree."),
                    });
                }
            }
            "allowRead" => {
                if policy.confined && !is_empty_array(val) {
                    return Err(CoreError::ChatAgentClaudeSettingsConflict {
                        detail: format!("{label} allow commands to read outside the worktree."),
                    });
                }
            }
            "denyWrite" | "denyRead" => {}
            _ => {
                return Err(CoreError::ChatAgentClaudeSettingsConflict {
                    detail: format!(
                        "{label} set a sandbox filesystem option (\"{key}\") Hyprlayer doesn't recognize."
                    ),
                });
            }
        }
    }
    Ok(())
}

fn is_empty_array(val: &Value) -> bool {
    val.is_null() || val.as_array().is_some_and(Vec::is_empty)
}

#[derive(Debug, Clone, Default)]
pub struct ConfinedPaths {
    pub worktree: PathBuf,
    pub thoughts: Vec<PathBuf>,
    pub git_dir: Option<PathBuf>,
    pub git_common: Option<PathBuf>,
    pub read_caches: Vec<PathBuf>,
    pub temp_dirs: Vec<PathBuf>,
    pub secret_deny_read: Vec<PathBuf>,
}

impl ConfinedPaths {
    pub fn file_tool_write_roots(&self) -> Vec<PathBuf> {
        let mut out = vec![self.worktree.clone()];
        for dir in &self.thoughts {
            push_unique_path(&mut out, dir.clone());
        }
        out
    }

    pub fn sandbox_write_roots(&self) -> Vec<PathBuf> {
        let mut out = self.file_tool_write_roots();
        if let Some(git_dir) = &self.git_dir {
            push_unique_path(&mut out, git_dir.clone());
        }
        if let Some(common) = &self.git_common {
            for sub in ["objects", "refs", "logs"] {
                let p = common.join(sub);
                if p.exists() {
                    push_unique_path(&mut out, p);
                }
            }
        }
        for tmp in &self.temp_dirs {
            push_unique_path(&mut out, tmp.clone());
        }
        out
    }

    pub fn sandbox_read_roots(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(common) = &self.git_common {
            push_unique_path(&mut out, common.clone());
        }
        for dir in &self.read_caches {
            push_unique_path(&mut out, dir.clone());
        }
        out
    }

    pub fn git_read_only_paths(&self) -> Vec<PathBuf> {
        let dot_git = self.worktree.join(".git");
        let mut out = Vec::new();
        if self.git_dir.as_deref() != Some(dot_git.as_path()) {
            out.push(dot_git);
        }
        if let Some(git_dir) = &self.git_dir {
            for name in [
                "gitdir",
                "commondir",
                "config",
                "config.worktree",
                "hooks",
                "info",
                "modules",
            ] {
                push_unique_path(&mut out, git_dir.join(name));
            }
        }
        if let Some(common) = &self.git_common {
            for name in ["config", "config.worktree", "hooks", "info", "modules"] {
                push_unique_path(&mut out, common.join(name));
            }
        }
        collect_submodule_dot_git(&self.worktree, 0, &mut out);
        out
    }

    pub fn secret_deny_read_paths(&self) -> Vec<PathBuf> {
        self.secret_deny_read.clone()
    }
}

fn collect_submodule_dot_git(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth >= 8 {
        return;
    }
    let Ok(text) = std::fs::read_to_string(dir.join(".gitmodules")) else {
        return;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("path") {
            continue;
        }
        let rel = value.trim().trim_matches('"').trim_matches('\'');
        if rel.is_empty() || Path::new(rel).is_absolute() {
            continue;
        }
        let sub_dir = dir.join(rel);
        let resolved_sub = resolve_path_strict(&sub_dir);
        if path_starts_with_os(&resolved_sub, &resolve_path_strict(dir)) {
            push_unique_path(out, resolved_sub.join(".git"));
            collect_submodule_dot_git(&resolved_sub, depth + 1, out);
        }
    }
}

pub fn resolve_confined_paths(
    worktree: &Path,
    project_root: &Path,
    thoughts_dirs: &[PathBuf],
    home: &Path,
    env_var: impl Fn(&str) -> Option<String>,
    agent_name: &str,
    harness: Harness,
) -> Result<ConfinedPaths> {
    let wt = resolve_path_strict(worktree);
    let thoughts: Vec<PathBuf> = thoughts_dirs
        .iter()
        .map(|p| resolve_path_strict(p))
        .collect();
    let (git_dir, git_common) = derive_verified_git_dirs(&wt, project_root, agent_name, harness)?;

    let mut read_caches = Vec::new();
    let cargo_home = env_var("CARGO_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    let rustup_home = env_var("RUSTUP_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".rustup"));
    for candidate in [
        cargo_home.clone(),
        rustup_home,
        home.join(".npm"),
        home.join(".gitconfig"),
        home.join(".config").join("git"),
    ] {
        if candidate.exists() {
            push_unique_path(&mut read_caches, resolve_path_strict(&candidate));
        }
    }
    #[cfg(target_os = "macos")]
    {
        for sys in [
            PathBuf::from("/opt/homebrew"),
            PathBuf::from("/usr/local"),
            PathBuf::from("/Library/Developer"),
            PathBuf::from("/Applications/Xcode.app"),
            PathBuf::from("/var/db"),
        ] {
            if sys.exists() {
                push_unique_path(&mut read_caches, resolve_path_strict(&sys));
            }
        }
    }

    let mut secret_deny_read = Vec::new();
    for secret in [
        cargo_home.join("credentials"),
        cargo_home.join("credentials.toml"),
        home.join(".config").join("git").join("credentials"),
        home.join(".git-credentials"),
        home.join(".npmrc"),
        home.join(".npm").join(".npmrc"),
    ] {
        push_unique_path(&mut secret_deny_read, resolve_path_strict(&secret));
    }

    let mut temp_dirs = Vec::new();
    let sys_tmp = std::env::temp_dir();
    if sys_tmp.exists() {
        push_unique_path(&mut temp_dirs, resolve_path_strict(&sys_tmp));
    }

    Ok(ConfinedPaths {
        worktree: wt,
        thoughts,
        git_dir,
        git_common,
        read_caches,
        temp_dirs,
        secret_deny_read,
    })
}

fn is_bare_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir()
}

fn resolve_git_common_dir(git_dir: &Path) -> Option<PathBuf> {
    if git_dir.join("commondir").symlink_metadata().is_ok() {
        read_commondir_file(git_dir)
    } else if is_bare_git_dir(git_dir) {
        Some(resolve_path_strict(git_dir))
    } else {
        None
    }
}

fn derive_verified_git_dirs(
    wt: &Path,
    project_root: &Path,
    agent_name: &str,
    harness: Harness,
) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    let mismatch = |detail: &str| CoreError::ChatAgentSandboxUnavailable {
        name: agent_name.to_string(),
        harness,
        detail: detail.to_string(),
    };
    let proj = resolve_path_strict(project_root);
    let proj_dot_git = proj.join(".git");
    let wt_dot_git = wt.join(".git");
    let proj_has_dot_git = proj_dot_git.exists();
    if !proj_has_dot_git && !is_bare_git_dir(&proj) {
        if wt_dot_git.exists() || wt_dot_git.symlink_metadata().is_ok() {
            return Err(mismatch(
                "this worktree has an unexpected .git entry that does not match the project",
            ));
        }
        return Ok((None, None));
    }
    let expected_common = if !proj_has_dot_git {
        proj.clone()
    } else if proj_dot_git.is_dir() {
        resolve_path_strict(&proj_dot_git)
    } else {
        let proj_git_dir = read_gitdir_file(&proj_dot_git, &proj)
            .ok_or_else(|| mismatch("the project repository's .git file could not be verified"))?;
        resolve_git_common_dir(&proj_git_dir).ok_or_else(|| {
            mismatch("the project repository's git commondir could not be verified")
        })?
    };

    if wt == proj {
        if !proj_has_dot_git {
            return Ok((Some(expected_common.clone()), Some(expected_common)));
        }
        let meta = std::fs::symlink_metadata(&wt_dot_git).map_err(|_| {
            mismatch("this worktree's .git entry is missing or does not match the project")
        })?;
        if meta.file_type().is_symlink() {
            return Err(mismatch(
                "this worktree's .git entry is a symlink and does not match the project",
            ));
        }
        if proj_dot_git.is_dir() {
            if !meta.is_dir() || resolve_path_strict(&wt_dot_git) != expected_common {
                return Err(mismatch(
                    "this worktree's .git directory does not match the project repository",
                ));
            }
            return Ok((Some(expected_common.clone()), Some(expected_common)));
        }
        let git_dir = read_gitdir_file(&wt_dot_git, wt)
            .ok_or_else(|| mismatch("this worktree's .git file does not match the project"))?;
        let common = resolve_git_common_dir(&git_dir)
            .ok_or_else(|| mismatch("this worktree's git commondir does not match the project"))?;
        if common != expected_common {
            return Err(mismatch(
                "this worktree's git metadata does not match the project repository",
            ));
        }
        return Ok((Some(git_dir), Some(expected_common)));
    }

    let expected_git_dir = find_worktree_git_dir(&expected_common, wt).ok_or_else(|| {
        mismatch("this worktree's git metadata does not match the project repository")
    })?;
    let wt_meta = std::fs::symlink_metadata(&wt_dot_git).map_err(|_| {
        mismatch("this worktree's .git file is missing or does not match the project")
    })?;
    if !wt_meta.file_type().is_file() {
        return Err(mismatch(
            "this worktree's .git file was replaced and does not match the project",
        ));
    }
    let pointed = read_gitdir_file(&wt_dot_git, wt).ok_or_else(|| {
        mismatch("this worktree's .git file could not be read or does not match the project")
    })?;
    if pointed != expected_git_dir {
        return Err(mismatch(
            "this worktree's .git file does not point to the project repository's worktree entry",
        ));
    }
    let common = read_commondir_file(&expected_git_dir)
        .ok_or_else(|| mismatch("this worktree's git commondir is missing or invalid"))?;
    if common != expected_common {
        return Err(mismatch(
            "this worktree's git commondir does not match the project repository",
        ));
    }
    Ok((Some(expected_git_dir), Some(expected_common)))
}

fn find_worktree_git_dir(common_dir: &Path, wt: &Path) -> Option<PathBuf> {
    let expected_dot_git = wt.join(".git");
    let entries = std::fs::read_dir(common_dir.join("worktrees")).ok()?;
    for entry in entries.flatten() {
        let dir = entry.path();
        let gitdir_file = dir.join("gitdir");
        let Ok(meta) = std::fs::symlink_metadata(&gitdir_file) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&gitdir_file) else {
            continue;
        };
        let target = raw.trim();
        if target.is_empty() {
            continue;
        }
        let resolved = if Path::new(target).is_absolute() {
            resolve_path_strict(Path::new(target))
        } else {
            resolve_path_strict(&dir.join(target))
        };
        if resolved == expected_dot_git {
            return Some(resolve_path_strict(&dir));
        }
    }
    None
}

fn read_gitdir_file(dot_git: &Path, base: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot_git).ok()?;
    let raw = text.trim().strip_prefix("gitdir:")?.trim();
    if raw.is_empty() {
        return None;
    }
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        base.join(raw)
    };
    Some(resolve_path_strict(&joined))
}

fn read_commondir_file(git_dir: &Path) -> Option<PathBuf> {
    let path = git_dir.join("commondir");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        git_dir.join(raw)
    };
    Some(resolve_path_strict(&joined))
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|p| p == &path) {
        list.push(path);
    }
}
