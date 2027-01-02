// WHY: opencode's last matching rule wins and inline config loads last, so a spawn's rules
// carry the user's stricter choices.

use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode};
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde_json::{Value, json};

use crate::agent_protections::{
    AgentLimit, AgentLimitConfig, LimitSupport, RuleTarget, validate_and_normalize_rules,
};
use crate::agents::AgentRuleAction;

pub fn limit_support(limit: AgentLimit<'_>) -> LimitSupport {
    match limit {
        AgentLimit::SkillsPreload | AgentLimit::Memory | AgentLimit::AutoMode => {
            LimitSupport::disabled("Not on OpenCode")
        }
        AgentLimit::NetworkOff { .. } => LimitSupport::disabled_and_refused(
            "Not on OpenCode",
            "OpenCode can't keep this agent offline",
        ),
        AgentLimit::OutsideWorktree { .. } => LimitSupport::disabled_and_refused(
            "Not on OpenCode",
            "OpenCode can't keep this agent in the worktree",
        ),
        AgentLimit::Rule { target, action } if translate_rule(target, action).is_none() => {
            LimitSupport::UNSUPPORTED
        }
        AgentLimit::Tools
        | AgentLimit::Mcp
        | AgentLimit::RestrictSkills
        | AgentLimit::Delegates
        | AgentLimit::SandboxDefaultMode
        | AgentLimit::Rule { .. } => LimitSupport::Supported,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulePlan {
    Shell {
        blanket_deny: bool,
    },
    WebFetch {
        deny_patterns: Vec<String>,
    },
    Direct {
        action: String,
        resource: String,
        mcp_server: Option<String>,
    },
}

pub fn mcp_segment(raw: &str, preserve_wildcards: bool) -> String {
    raw.chars()
        .map(|c| {
            let keep = c.is_ascii_alphanumeric()
                || matches!(c, '_' | '-')
                || (preserve_wildcards && matches!(c, '*' | '?'));
            if keep { c } else { '_' }
        })
        .collect()
}

pub fn mcp_server_prefix(server: &str) -> String {
    format!("{}_*", mcp_segment(server, false))
}

pub fn action_for_tool(tool: &str) -> Option<String> {
    let base = tool.split_once('(').map_or(tool, |(b, _)| b).trim();
    if let Some(rest) = base.strip_prefix("mcp__") {
        return match rest.split_once("__") {
            Some((server, name)) if !server.is_empty() && !name.is_empty() => Some(format!(
                "{}_{}",
                mcp_segment(server, true),
                mcp_segment(name, true)
            )),
            _ if !rest.is_empty() => Some(format!("{}_*", mcp_segment(rest, true))),
            _ => None,
        };
    }
    match base {
        "Read" => Some("read"),
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => Some("edit"),
        "Bash" | "PowerShell" => Some("shell"),
        "Glob" => Some("glob"),
        "Grep" => Some("grep"),
        "WebFetch" => Some("webfetch"),
        "WebSearch" => Some("websearch"),
        "Agent" | "Task" => Some("subagent"),
        "Skill" => Some("skill"),
        _ => None,
    }
    .map(str::to_string)
}

pub fn translate_rule(target: &RuleTarget, action: AgentRuleAction) -> Option<RulePlan> {
    match target {
        RuleTarget::Bash { prefix, .. } | RuleTarget::PowerShell { prefix, .. } => {
            Some(RulePlan::Shell {
                blanket_deny: action == AgentRuleAction::Deny && prefix.is_none(),
            })
        }
        RuleTarget::Tool { name, arg } if name.starts_with("mcp__") => {
            translate_mcp_rule(name, arg.as_deref(), action)
        }
        RuleTarget::Tool { name, arg } if name == "WebFetch" => {
            translate_webfetch_rule(arg.as_deref(), action)
        }
        RuleTarget::Tool { name, arg } => translate_direct_rule(name, arg.as_deref()),
    }
}

fn mcp_allow_collides(rule_server: &str, oc_action: &str, known_servers: &[String]) -> bool {
    if rule_server.contains(['*', '?']) {
        return true;
    }
    known_servers.iter().any(|other| {
        if other == rule_server {
            return false;
        }
        let prefix = format!("{}_", mcp_segment(other, false));
        oc_action.starts_with(&prefix) || opencode_wildcard_matches(&prefix, oc_action, false)
    })
}

fn translate_mcp_rule(name: &str, arg: Option<&str>, action: AgentRuleAction) -> Option<RulePlan> {
    let rest = name.strip_prefix("mcp__")?;
    let server = rest.split_once("__").map_or(rest, |(s, _)| s);
    let is_wildcard_allow = action == AgentRuleAction::Allow && server == "*";
    (arg.is_none() && !is_wildcard_allow)
        .then(|| action_for_tool(name))
        .flatten()
        .map(|oc_action| RulePlan::Direct {
            action: oc_action,
            resource: ANY.into(),
            mcp_server: Some(server.to_string()),
        })
}

fn normalize_webfetch_raw_url(raw: &str) -> Option<String> {
    let Some((scheme, after_scheme)) = raw.split_once("://") else {
        let host_part = raw.split(['/', '?', '#']).next().unwrap_or(raw);
        return host_part.is_ascii().then(|| raw.to_string());
    };
    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let (authority, tail) = after_scheme.split_at(auth_end);
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((user, rest)) => (format!("{user}@"), rest),
        None => (String::new(), authority),
    };
    let (host_norm, port) = if let Some(rest) = hostport.strip_prefix('[') {
        let (addr, after_bracket) = rest.split_once(']')?;
        if !addr.is_ascii() {
            return None;
        }
        let norm = addr.parse::<std::net::Ipv6Addr>().map_or_else(
            |_| format!("[{}]", addr.to_ascii_lowercase()),
            |ip| format!("[{ip}]"),
        );
        (norm, after_bracket)
    } else if let Some((h, p)) = hostport.rsplit_once(':')
        && p.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '*' | '?'))
    {
        if !h.is_ascii() {
            return None;
        }
        (h.to_ascii_lowercase(), &hostport[h.len()..])
    } else {
        if !hostport.is_ascii() {
            return None;
        }
        (hostport.to_ascii_lowercase(), "")
    };
    Some(format!(
        "{}://{userinfo}{host_norm}{port}{tail}",
        scheme.to_ascii_lowercase()
    ))
}

fn translate_webfetch_rule(arg: Option<&str>, action: AgentRuleAction) -> Option<RulePlan> {
    let Some(arg) = arg else {
        return Some(RulePlan::Direct {
            action: WEBFETCH.into(),
            resource: ANY.into(),
            mcp_server: None,
        });
    };
    let Some(domain_pat) = arg.strip_prefix("domain:") else {
        let deny_patterns = if action == AgentRuleAction::Deny {
            vec![normalize_webfetch_raw_url(arg)?]
        } else {
            Vec::new()
        };
        return Some(RulePlan::WebFetch { deny_patterns });
    };
    let want = domain_pat.trim().trim_end_matches('.').to_ascii_lowercase();
    if action != AgentRuleAction::Deny {
        return (!want.is_empty()).then(|| RulePlan::WebFetch {
            deny_patterns: Vec::new(),
        });
    }
    if !want.is_ascii() {
        return None;
    }
    let patterns = webfetch_domain_deny_patterns(&want)?;
    Some(RulePlan::WebFetch {
        deny_patterns: patterns,
    })
}

fn webfetch_domain_hosts(want: &str) -> Option<(Vec<String>, bool)> {
    if want.is_empty()
        || want
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '/'))
    {
        return None;
    }
    if want.contains(':') || want.contains('[') || want.contains(']') {
        let bare = want
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(want);
        if bare.is_empty() || bare.contains(['[', ']']) || !bare.contains(':') {
            return None;
        }
        if let Ok(ip) = bare.parse::<std::net::Ipv6Addr>() {
            return Some((
                dedup_strings([format!("[{ip}]"), format!("[{bare}]")]),
                true,
            ));
        }
        let is_wild_v6 = bare.contains(['*', '?'])
            && bare
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.' | '*' | '?'));
        return is_wild_v6.then(|| (vec![format!("[{bare}]")], true));
    }
    let hosts = match want.strip_prefix("*.") {
        Some(bare) => vec![bare.to_string(), want.to_string()],
        None if want.contains(['*', '?']) => vec![want.to_string()],
        None => vec![want.to_string(), format!("*.{want}")],
    };
    Some((hosts, false))
}

fn webfetch_domain_deny_patterns(want: &str) -> Option<Vec<String>> {
    if want == ANY {
        return Some(vec![ANY.into()]);
    }
    let (hosts, is_ipv6) = webfetch_domain_hosts(want)?;
    let hosts: &[String] = &hosts;
    const DOMAIN_SUFFIXES: [&str; 8] = ["", "/*", "?*", ":*", ".", "./*", ".?*", ".:*"];
    const IPV6_SUFFIXES: [&str; 4] = ["", "/*", "?*", ":*"];
    let suffixes: &[&str] = if is_ipv6 {
        &IPV6_SUFFIXES
    } else {
        &DOMAIN_SUFFIXES
    };
    Some(
        ["http", "https"]
            .into_iter()
            .flat_map(|scheme| {
                ["", "*@"].into_iter().flat_map(move |auth| {
                    hosts.iter().flat_map(move |host| {
                        suffixes
                            .iter()
                            .map(move |suffix| format!("{scheme}://{auth}{host}{suffix}"))
                    })
                })
            })
            .collect(),
    )
}

fn translate_direct_rule(name: &str, arg: Option<&str>) -> Option<RulePlan> {
    let oc_action = action_for_tool(name)?;
    let is_file_tool = matches!(
        name,
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit"
    );
    let resource = match arg {
        None => ANY.into(),
        Some(a) if is_file_tool => normalize_file_resource(a),
        Some(a) => a.to_string(),
    };
    Some(RulePlan::Direct {
        action: oc_action,
        resource,
        mcp_server: None,
    })
}

fn normalize_file_resource(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("//")
        .map(|abs| format!("/{abs}"))
        .or_else(|| trimmed.strip_prefix("./").map(str::to_string))
        .or_else(|| trimmed.strip_prefix('/').map(str::to_string))
        .unwrap_or_else(|| trimmed.to_string())
}

const STANDARD_ACTIONS: [&str; 9] = [
    "read",
    "edit",
    "shell",
    "glob",
    "grep",
    "webfetch",
    "websearch",
    "subagent",
    "skill",
];

struct DisallowedSplits {
    whole_actions: Vec<String>,
    skills: Vec<String>,
    subagents: Vec<String>,
}

fn oc_rule(action: &str, resource: &str, effect: &str) -> Value {
    json!({ "action": action, "resource": resource, "effect": effect })
}

fn dedup_strings(items: impl IntoIterator<Item = String>) -> Vec<String> {
    items.into_iter().fold(Vec::new(), |mut acc, item| {
        if !acc.contains(&item) {
            acc.push(item);
        }
        acc
    })
}

fn parse_disallowed_tools(disallowed: &[String]) -> DisallowedSplits {
    let split = |prefix_a: &str, prefix_b: &str| {
        dedup_strings(disallowed.iter().filter_map(|tool| {
            let (base, rest) = tool.split_once('(')?;
            let target = rest.trim_end_matches(')').trim();
            let base = base.trim();
            ((base == prefix_a || base == prefix_b) && !target.is_empty())
                .then(|| target.to_string())
        }))
    };
    let whole_actions = dedup_strings(
        disallowed
            .iter()
            .filter(|tool| !tool.contains('('))
            .filter_map(|tool| action_for_tool(tool)),
    );
    DisallowedSplits {
        whole_actions,
        skills: split("Skill", "Skill"),
        subagents: split("Agent", "Task"),
    }
}

fn scoped_target_rules(
    action: &str,
    allowlist: Option<&[String]>,
    denied: &[String],
) -> Vec<Value> {
    match allowlist {
        Some(allowed) => std::iter::once(oc_rule(action, ANY, "deny"))
            .chain(
                allowed
                    .iter()
                    .filter(|name| !denied.iter().any(|d| d == *name))
                    .map(|name| oc_rule(action, name, "allow")),
            )
            .collect(),
        None => denied
            .iter()
            .map(|name| oc_rule(action, name, "deny"))
            .collect(),
    }
}

fn action_blanket_denied(rules: &[Value], action: &str) -> bool {
    rules
        .iter()
        .rev()
        .find(|r| {
            let a = r.get("action").and_then(Value::as_str);
            let res = r.get("resource").and_then(Value::as_str);
            a.is_some_and(|pat| opencode_wildcard_matches(action, pat, false)) && res == Some(ANY)
        })
        .is_some_and(|r| r.get("effect").and_then(Value::as_str) == Some("deny"))
}

fn direct_effect(
    want: AgentRuleAction,
    action: &str,
    safe_for_allow: bool,
    mode: Option<PermissionMode>,
    base_rules: &[Value],
) -> Option<&'static str> {
    let blocked_by_mode = want == AgentRuleAction::Allow
        && (!safe_for_allow
            || mode == Some(PermissionMode::DontAsk)
            || (mode == Some(PermissionMode::Plan) && action == EDIT));
    let blocked_by_deny =
        want != AgentRuleAction::Deny && action_blanket_denied(base_rules, action);
    if blocked_by_mode || blocked_by_deny {
        return None;
    }
    Some(match want {
        AgentRuleAction::Allow => "allow",
        AgentRuleAction::Ask if mode == Some(PermissionMode::DontAsk) => "deny",
        AgentRuleAction::Ask => "ask",
        AgentRuleAction::Deny => "deny",
    })
}

fn shell_plan_rules(base_rules: &[Value], planned: &[(AgentRuleAction, RulePlan)]) -> Vec<Value> {
    let shell_plans: Vec<bool> = planned
        .iter()
        .filter_map(|(_, plan)| match plan {
            RulePlan::Shell { blanket_deny } => Some(*blanket_deny),
            _ => None,
        })
        .collect();
    if shell_plans.iter().any(|&blanket| blanket) {
        return vec![oc_rule(SHELL, ANY, "deny")];
    }
    if shell_plans.is_empty() || action_blanket_denied(base_rules, SHELL) {
        return Vec::new();
    }
    let user_shell_denies = base_rules.iter().filter(|r| {
        r.get("action").and_then(Value::as_str) == Some(SHELL)
            && r.get("effect").and_then(Value::as_str) == Some("deny")
    });
    std::iter::once(oc_rule(SHELL, ANY, "ask"))
        .chain(user_shell_denies.cloned())
        .collect()
}

fn webfetch_plan_rules(
    base_rules: &[Value],
    config_files: &[PathBuf],
    planned: &[(AgentRuleAction, RulePlan)],
) -> Vec<Value> {
    let wf_plans: Vec<&[String]> = planned
        .iter()
        .filter_map(|(_, plan)| match plan {
            RulePlan::WebFetch { deny_patterns } => Some(deny_patterns.as_slice()),
            _ => None,
        })
        .collect();
    if wf_plans.is_empty() {
        return Vec::new();
    }
    let patterns = dedup_strings(wf_plans.iter().flat_map(|p| p.iter().cloned()));
    if patterns.iter().any(|p| p == ANY) {
        return vec![oc_rule(WEBFETCH, ANY, "deny")];
    }
    let user_wf = user_webfetch_policy(config_files, None);
    if action_blanket_denied(base_rules, WEBFETCH) || user_wf.is_blanket_denied() {
        return Vec::new();
    }
    std::iter::once(oc_rule(WEBFETCH, ANY, "ask"))
        .chain(user_wf.deny_rules())
        .chain(patterns.iter().map(|pat| oc_rule(WEBFETCH, pat, "deny")))
        .collect()
}

fn agent_rule_permissions(
    base_rules: &[Value],
    agent: &AgentLimitConfig,
    mode: Option<PermissionMode>,
    config_files: &[PathBuf],
) -> Vec<Value> {
    let Ok(normalized) = validate_and_normalize_rules(&agent.rules, Harness::Opencode, &agent.name)
    else {
        return Vec::new();
    };
    if normalized.is_empty() {
        return Vec::new();
    }
    // WHY: OpenCode evaluates permissions last-match-wins, so emit Allow, then Ask, then Deny.
    let planned: Vec<(AgentRuleAction, RulePlan)> = [
        AgentRuleAction::Allow,
        AgentRuleAction::Ask,
        AgentRuleAction::Deny,
    ]
    .into_iter()
    .flat_map(|want| {
        normalized
            .iter()
            .filter(move |r| r.action == want)
            .filter_map(move |r| translate_rule(&r.target, want).map(|p| (want, p)))
    })
    .collect();
    let direct = planned.iter().filter_map(|(want, plan)| match plan {
        RulePlan::Direct {
            action,
            resource,
            mcp_server,
        } => {
            let safe_for_allow = mcp_server
                .as_deref()
                .is_none_or(|server| !mcp_allow_collides(server, action, &agent.known_mcp_servers));
            direct_effect(*want, action, safe_for_allow, mode, base_rules)
                .map(|eff| oc_rule(action, resource, eff))
        }
        _ => None,
    });
    direct
        .chain(shell_plan_rules(base_rules, &planned))
        .chain(webfetch_plan_rules(base_rules, config_files, &planned))
        .collect()
}

fn standard_tool_denies(tools_limited: bool, allowed_actions: &[String]) -> Vec<Value> {
    if !tools_limited {
        return Vec::new();
    }
    STANDARD_ACTIONS
        .into_iter()
        .filter(|standard| !allowed_actions.iter().any(|a| a == standard))
        .map(|standard| oc_rule(standard, ANY, "deny"))
        .collect()
}

fn capability_rules(
    agent: &AgentLimitConfig,
    tools_limited: bool,
    allowed_actions: &[String],
    disallowed: &DisallowedSplits,
) -> Vec<Value> {
    let is_enabled = |action: &str| {
        (!tools_limited || allowed_actions.iter().any(|a| a == action))
            && !disallowed.whole_actions.iter().any(|a| a == action)
    };
    let skill_rules = match (agent.restrict_skills, is_enabled("skill")) {
        (true, false) => vec![oc_rule("skill", ANY, "deny")],
        (true, true) => scoped_target_rules("skill", Some(&agent.skills), &disallowed.skills),
        (false, true) => scoped_target_rules("skill", None, &disallowed.skills),
        (false, false) => Vec::new(),
    };
    let subagent_rules = if !agent.has_agent_tool || !is_enabled("subagent") {
        vec![oc_rule("subagent", ANY, "deny")]
    } else {
        scoped_target_rules(
            "subagent",
            agent.resolved_delegates.as_deref(),
            &disallowed.subagents,
        )
    };
    skill_rules.into_iter().chain(subagent_rules).collect()
}

pub fn action_forced_ask(
    rules: &[crate::agents::AgentRule],
    action: &str,
    mode: Option<PermissionMode>,
) -> bool {
    if mode == Some(PermissionMode::DontAsk) || rules.is_empty() || action.is_empty() {
        return false;
    }
    let winning = rules
        .iter()
        .filter_map(|r| {
            let RuleTarget::Tool { name, arg: None } =
                crate::agent_protections::parse_rule_pattern(&r.pattern).ok()?
            else {
                return None;
            };
            let oc_action = name
                .starts_with("mcp__")
                .then(|| action_for_tool(&name))??;
            opencode_wildcard_matches(action, &oc_action, false).then_some(r.action)
        })
        .map(|a| match a {
            AgentRuleAction::Allow => Effect::Allow,
            AgentRuleAction::Ask => Effect::Ask,
            AgentRuleAction::Deny => Effect::Deny,
        })
        .max();
    winning == Some(Effect::Ask)
}

pub fn agent_permissions(
    agent: &AgentLimitConfig,
    mode: Option<PermissionMode>,
    config_files: &[PathBuf],
) -> Vec<Value> {
    let mode_rules = match mode {
        Some(m) if m != PermissionMode::Auto => spawn_rules(m, config_files, None),
        _ => Vec::new(),
    };
    let tools_limited = agent.tools_explicit || !agent.tools.is_empty();
    let allowed_actions = tools_limited
        .then(|| dedup_strings(agent.tools.iter().filter_map(|t| action_for_tool(t))))
        .unwrap_or_default();
    let disallowed = parse_disallowed_tools(&agent.disallowed_tools);
    let hard_denies: Vec<Value> = agent
        .disabled_mcp_servers
        .iter()
        .map(|server| oc_rule(&mcp_server_prefix(server), ANY, "deny"))
        .chain(
            disallowed
                .whole_actions
                .iter()
                .map(|action| oc_rule(action, ANY, "deny")),
        )
        .chain(
            disallowed
                .skills
                .iter()
                .map(|skill| oc_rule("skill", skill, "deny")),
        )
        .chain(
            disallowed
                .subagents
                .iter()
                .map(|sub| oc_rule("subagent", sub, "deny")),
        )
        .collect();
    let base_rules: Vec<Value> = mode_rules
        .into_iter()
        .chain(standard_tool_denies(tools_limited, &allowed_actions))
        .chain(hard_denies.iter().cloned())
        .chain(capability_rules(
            agent,
            tools_limited,
            &allowed_actions,
            &disallowed,
        ))
        .collect();
    let extra = agent_rule_permissions(&base_rules, agent, mode, config_files);
    // WHY: switched-off MCP servers and disallowedTools win over every Allow/Ask rule under OpenCode's last-match-wins evaluation.
    base_rules
        .into_iter()
        .chain(extra)
        .chain(hard_denies)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Effect {
    Allow,
    Ask,
    Deny,
}

impl Effect {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "allow" => Some(Self::Allow),
            "ask" => Some(Self::Ask),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    action: String,
    resource: String,
    effect: Effect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebFetchEffect {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Default)]
pub struct UserWebFetchPolicy {
    rules: Vec<Rule>,
}

impl UserWebFetchPolicy {
    pub fn is_blanket_denied(&self) -> bool {
        self.rules
            .iter()
            .rev()
            .find(|r| r.resource == ANY)
            .is_some_and(|r| r.effect == Effect::Deny)
    }

    pub fn deny_rules(&self) -> Vec<serde_json::Value> {
        self.rules
            .iter()
            .filter(|r| r.effect == Effect::Deny)
            .map(|r| {
                serde_json::json!({
                    "action": WEBFETCH,
                    "resource": r.resource,
                    "effect": Effect::Deny.as_str(),
                })
            })
            .collect()
    }

    pub fn effect_for(&self, url: &str) -> WebFetchEffect {
        let matched = self
            .rules
            .iter()
            .rev()
            .find(|r| opencode_wildcard_matches(url, &r.resource, cfg!(windows)));
        match matched.map(|r| r.effect) {
            Some(Effect::Deny) => WebFetchEffect::Deny,
            Some(Effect::Ask) => WebFetchEffect::Ask,
            Some(Effect::Allow) | None => WebFetchEffect::Allow,
        }
    }
}

const ANY: &str = "*";
const SHELL: &str = "shell";
const EDIT: &str = "edit";
const WEBFETCH: &str = "webfetch";

pub fn user_webfetch_policy(files: &[PathBuf], inline: Option<&str>) -> UserWebFetchPolicy {
    let rules = load_user_rules(files, inline)
        .into_iter()
        .filter(|r| opencode_wildcard_matches(WEBFETCH, &r.action, false))
        .collect();
    UserWebFetchPolicy { rules }
}

fn opencode_wildcard_matches(input: &str, pattern: &str, ignore_case: bool) -> bool {
    let norm_in = input.replace('\\', "/");
    let norm_pat = pattern.replace('\\', "/");
    let (in_s, pat_s) = if ignore_case {
        (norm_in.to_ascii_lowercase(), norm_pat.to_ascii_lowercase())
    } else {
        (norm_in, norm_pat)
    };
    if let Some(prefix) = pat_s.strip_suffix(" *") {
        if crate::agent_protections::glob_match(prefix, &in_s) {
            return true;
        }
        let with_space = format!("{prefix} *");
        return crate::agent_protections::glob_match(&with_space, &in_s);
    }
    crate::agent_protections::glob_match(&pat_s, &in_s)
}

fn mode_effects(mode: PermissionMode) -> &'static [(&'static str, Effect)] {
    match mode {
        PermissionMode::Plan => &[(SHELL, Effect::Ask), (EDIT, Effect::Deny)],
        PermissionMode::DontAsk => &[(SHELL, Effect::Deny), (EDIT, Effect::Deny)],
        PermissionMode::Default => &[(SHELL, Effect::Ask), (EDIT, Effect::Ask)],
        PermissionMode::AcceptEdits => &[(SHELL, Effect::Ask), (EDIT, Effect::Allow)],
        PermissionMode::Auto | PermissionMode::BypassPermissions => &[],
    }
}

pub fn config_files(config_home: &Path, custom: Option<PathBuf>, cwd: &Path) -> Vec<PathBuf> {
    let names = ["opencode.json", "opencode.jsonc"];
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut dirs: Vec<&Path> = cwd.ancestors().collect();
    dirs.reverse();
    let global = config_home.join("opencode");
    names
        .iter()
        .map(|name| global.join(name))
        .chain(custom)
        .chain(
            dirs.iter()
                .flat_map(|dir| names.iter().map(move |name| dir.join(name))),
        )
        .chain(dirs.iter().flat_map(|dir| {
            names
                .iter()
                .map(move |name| dir.join(".opencode").join(name))
        }))
        .collect()
}

pub fn spawn_rules(
    mode: PermissionMode,
    files: &[PathBuf],
    inline: Option<&str>,
) -> Vec<serde_json::Value> {
    let effects = mode_effects(mode);
    if effects.is_empty() {
        return Vec::new();
    }
    let user = load_user_rules(files, inline);
    effects
        .iter()
        .flat_map(|&(action, effect)| over_user(&user, action, effect))
        .map(|rule| {
            serde_json::json!({
                "action": rule.action,
                "resource": rule.resource,
                "effect": rule.effect.as_str(),
            })
        })
        .collect()
}

pub fn hyprlayer_mcp_rules(files: &[PathBuf], inline: Option<&str>) -> Vec<serde_json::Value> {
    let user = load_user_rules(files, inline);
    crate::runtime::agent_control::inject::all_mcp_tools()
        .filter(|tool| !user_restricts_tool(&user, tool))
        .map(|tool| {
            serde_json::json!({
                "action": format!("hyprlayer_{tool}"),
                "resource": ANY,
                "effect": Effect::Allow.as_str(),
            })
        })
        .collect()
}

fn load_user_rules(files: &[PathBuf], inline: Option<&str>) -> Vec<Rule> {
    files
        .iter()
        .filter_map(|path| read_doc(path))
        .chain(inline.and_then(|raw| parse_doc(raw, "OPENCODE_CONFIG_CONTENT")))
        .flatten()
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UserEffect {
    None,
    CatchAllDeny,
    SpecificRestrict,
}

fn user_restricts_tool(user: &[Rule], tool: &str) -> bool {
    let oc_action = format!("hyprlayer_{tool}");
    let claude_tool = format!("mcp__hyprlayer__{tool}");
    let mut state = UserEffect::None;
    let mut narrow = false;
    for r in user {
        let is_any = r.action == ANY;
        let matches_specific = !is_any
            && (crate::agent_protections::glob_match(&r.action, &oc_action)
                || r.action == "hyprlayer"
                || crate::agent_protections::claude_rule_matches_tool(&r.action, &claude_tool));
        if !is_any && !matches_specific {
            continue;
        }
        if r.resource == ANY {
            match (is_any, r.effect) {
                (true, Effect::Deny) => {
                    state = UserEffect::CatchAllDeny;
                    narrow = false;
                }
                (true, Effect::Allow) | (false, Effect::Allow) => {
                    state = UserEffect::None;
                    narrow = false;
                }
                (true, Effect::Ask) => {
                    if state == UserEffect::CatchAllDeny {
                        state = UserEffect::None;
                    }
                }
                (false, Effect::Ask | Effect::Deny) => {
                    state = UserEffect::SpecificRestrict;
                    narrow = false;
                }
            }
        } else if (matches_specific && r.effect != Effect::Allow)
            || (is_any && r.effect == Effect::Deny)
        {
            narrow = true;
        }
    }
    state != UserEffect::None || narrow
}

fn over_user(user: &[Rule], action: &str, effect: Effect) -> Vec<Rule> {
    let relevant: Vec<&Rule> = user
        .iter()
        .filter(|r| r.action == action || r.action == ANY)
        .collect();
    let last_any = relevant.iter().rposition(|r| r.resource == ANY);
    let theirs = last_any.map_or(Effect::Allow, |at| relevant[at].effect);
    let after = last_any.map_or(0, |at| at + 1);
    std::iter::once(Rule {
        action: action.to_string(),
        resource: ANY.to_string(),
        effect: effect.max(theirs),
    })
    .chain(
        relevant[after..]
            .iter()
            .filter(|r| r.action == action)
            .map(|r| (*r).clone()),
    )
    .collect()
}

fn read_doc(path: &Path) -> Option<Vec<Rule>> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_doc(&raw, &path.display().to_string())
}

fn parse_doc(raw: &str, from: &str) -> Option<Vec<Rule>> {
    match serde_json::from_str::<Doc>(&strip_jsonc(raw)) {
        Ok(doc) => Some(doc.rules()),
        Err(e) => {
            tracing::warn!(
                "opencode config {from} doesn't parse, so its permissions count for nothing: {e}"
            );
            None
        }
    }
}

#[derive(Deserialize)]
struct Doc {
    #[serde(default)]
    permission: Option<Permission>,
    #[serde(default)]
    permissions: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Permission {
    All(String),
    Tools(Ordered<ToolPermission>),
    Other(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ToolPermission {
    All(String),
    Patterns(Ordered<String>),
    Other(IgnoredAny),
}

impl Doc {
    fn rules(self) -> Vec<Rule> {
        let rule = |action: &str, resource: &str, effect: &str| {
            Effect::parse(effect).map(|effect| Rule {
                action: action.to_string(),
                resource: resource.to_string(),
                effect,
            })
        };
        let keyed = match self.permission {
            Some(Permission::All(effect)) => rule(ANY, ANY, &effect).into_iter().collect(),
            Some(Permission::Tools(Ordered(tools))) => tools
                .into_iter()
                .flat_map(|(key, value)| {
                    let action = if key == "bash" { SHELL } else { key.as_str() };
                    match value {
                        ToolPermission::All(effect) => {
                            rule(action, ANY, &effect).into_iter().collect()
                        }
                        ToolPermission::Patterns(Ordered(patterns)) => patterns
                            .iter()
                            .filter_map(|(resource, effect)| rule(action, resource, effect))
                            .collect(),
                        ToolPermission::Other(_) => Vec::new(),
                    }
                })
                .collect(),
            Some(Permission::Other(_)) | None => Vec::new(),
        };
        let listed = self.permissions.iter().filter_map(|entry| {
            let field = |name| entry.get(name).and_then(serde_json::Value::as_str);
            rule(field("action")?, field("resource")?, field("effect")?)
        });
        keyed.into_iter().chain(listed).collect()
    }
}

struct Ordered<V>(Vec<(String, V)>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Ordered<V> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries<V>(std::marker::PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for Entries<V> {
            type Value = Ordered<V>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(Entries(std::marker::PhantomData))
    }
}

fn strip_jsonc(raw: &str) -> String {
    drop_trailing_commas(&drop_comments(raw))
}

fn copy_string(chars: &mut impl Iterator<Item = char>, out: &mut String) {
    while let Some(c) = chars.next() {
        out.push(c);
        match c {
            '\\' => out.extend(chars.next()),
            '"' => break,
            _ => {}
        }
    }
}

fn drop_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('"', _) => {
                out.push(c);
                copy_string(&mut chars, &mut out);
            }
            ('/', Some('/')) => {
                chars.by_ref().find(|&n| n == '\n');
                out.push('\n');
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                chars
                    .by_ref()
                    .find(|&n| std::mem::replace(&mut last, n) == '*' && n == '/');
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

fn drop_trailing_commas(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                copy_string(&mut chars, &mut out);
            }
            ',' => {
                let gap: String =
                    std::iter::from_fn(|| chars.next_if(|n| n.is_whitespace())).collect();
                if !matches!(chars.peek(), Some('}' | ']')) {
                    out.push(c);
                }
                out.push_str(&gap);
            }
            _ => out.push(c),
        }
    }
    out
}
