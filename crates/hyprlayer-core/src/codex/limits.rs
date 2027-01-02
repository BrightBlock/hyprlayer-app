use serde_json::{Map, Value, json};

use crate::agent_protections::{AgentLimit, LimitSupport, RuleTarget};
use crate::agents::AgentRuleAction;

pub fn limit_support(limit: AgentLimit<'_>) -> LimitSupport {
    match limit {
        AgentLimit::Tools | AgentLimit::SkillsPreload | AgentLimit::Memory => {
            LimitSupport::disabled("Not on Codex")
        }
        AgentLimit::RestrictSkills => LimitSupport::disabled_and_refused(
            "Not on Codex",
            "Codex can't restrict skills for this agent.",
        ),
        AgentLimit::Delegates => LimitSupport::disabled_and_refused(
            "On/off only on Codex",
            "Codex can't limit which helpers this agent can delegate to.",
        ),
        AgentLimit::NetworkOff { is_windows: true } => {
            LimitSupport::refused("Codex on Windows can't keep this agent offline")
        }
        AgentLimit::OutsideWorktree {
            is_windows: true, ..
        } => LimitSupport::refused("Codex on Windows can't keep this agent in the worktree"),
        AgentLimit::OutsideWorktree {
            is_windows: false,
            network_off: false,
        } => LimitSupport::refused(
            "Codex can't keep this agent in the worktree while network access is on",
        ),
        AgentLimit::SandboxDefaultMode => LimitSupport::refused(
            "Codex can't ask first and keep this agent's limits. Choose Accept edits, or use another provider.",
        ),
        AgentLimit::Rule {
            action: AgentRuleAction::Ask,
            ..
        } => LimitSupport::refused(
            "Codex can't ask before the commands this agent's rules name. Use another provider, or change those rules to Deny.",
        ),
        AgentLimit::Rule { target, .. } if !matches!(target, RuleTarget::Bash { .. }) => {
            LimitSupport::UNSUPPORTED
        }
        AgentLimit::Mcp
        | AgentLimit::AutoMode
        | AgentLimit::NetworkOff { is_windows: false }
        | AgentLimit::OutsideWorktree {
            is_windows: false,
            network_off: true,
        }
        | AgentLimit::Rule { .. } => LimitSupport::Supported,
    }
}

pub fn disabled_mcp_servers_config(
    codex_config: Option<&Value>,
    disabled: &[String],
) -> Option<Value> {
    let configured = codex_config
        .and_then(|c| c.pointer("/config/mcp_servers"))
        .and_then(Value::as_object)?;
    let overrides: Map<String, Value> = disabled
        .iter()
        .filter(|name| configured.contains_key(name.as_str()))
        .map(|name| (name.clone(), json!({ "enabled": false })))
        .collect();
    (!overrides.is_empty()).then(|| json!({ "mcp_servers": overrides }))
}

pub fn disable_subagents_args(disable: bool) -> Vec<String> {
    if !disable {
        return Vec::new();
    }
    [
        "-c",
        "agents.enabled=false",
        "-c",
        "features.multi_agent=false",
        "-c",
        "features.multi_agent_v2=false",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}
