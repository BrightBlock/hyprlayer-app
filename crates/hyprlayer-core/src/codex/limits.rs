use hyprlayer_models::Harness;
use serde_json::{Map, Value, json};

use crate::agent_protections::AgentLimitConfig;
use crate::contract::rules::{AgentRuleAction, RuleTarget};
use crate::contract::support::{AgentLimit, LimitSupport};
use crate::error::{CoreError, Result};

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
        | AgentLimit::DelegatesToggle
        | AgentLimit::AutoMode
        | AgentLimit::NetworkOff { is_windows: false }
        | AgentLimit::OutsideWorktree {
            is_windows: false,
            network_off: true,
        }
        | AgentLimit::Rule { .. } => LimitSupport::Supported,
    }
}

pub fn apply_disabled_mcp_servers(
    params: &mut Value,
    codex_config: Option<&Value>,
    disabled: &[String],
    agent_name: &str,
) -> Result<()> {
    if disabled.is_empty() {
        return Ok(());
    }
    let bad_shape = || CoreError::ChatAgentSandboxUnavailable {
        name: agent_name.to_string(),
        harness: Harness::Codex,
        detail:
            "Codex returned an unexpected MCP configuration while MCP servers are switched off."
                .into(),
    };
    let cfg = codex_config
        .and_then(|c| c.get("config"))
        .and_then(Value::as_object)
        .ok_or_else(bad_shape)?;
    let configured = match cfg.get("mcp_servers") {
        None | Some(Value::Null) => return Ok(()),
        Some(Value::Object(map)) => map,
        Some(_) => return Err(bad_shape()),
    };
    let overrides: Vec<(String, Value)> = disabled
        .iter()
        .filter(|name| configured.contains_key(name.as_str()))
        .map(|name| (name.clone(), json!({ "enabled": false })))
        .collect();
    if !overrides.is_empty() {
        merge_mcp_server_overrides(params, overrides);
    }
    Ok(())
}

fn merge_mcp_server_overrides(params: &mut Value, overrides: Vec<(String, Value)>) {
    let root = params.as_object_mut().expect("thread params object");
    let cfg = root
        .entry("config".to_string())
        .or_insert_with(|| json!({}));
    if !cfg.is_object() {
        *cfg = json!({});
    }
    let servers = cfg
        .as_object_mut()
        .expect("config object")
        .entry("mcp_servers".to_string())
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    servers
        .as_object_mut()
        .expect("mcp_servers object")
        .extend(overrides);
}

pub fn disable_agents(limits: &AgentLimitConfig) -> bool {
    !limits.has_agent_tool
}

pub fn mcp_servers(
    limits: &AgentLimitConfig,
    servers: Option<&Map<String, Value>>,
) -> Option<Map<String, Value>> {
    let out: Map<String, Value> = servers?
        .iter()
        .filter(|(name, cfg)| {
            name.as_str() != "hyprlayer"
                && cfg.is_object()
                && !limits.disabled_mcp_servers.iter().any(|d| d == *name)
        })
        .map(|(name, cfg)| (name.clone(), cfg.clone()))
        .collect();
    (!out.is_empty()).then_some(out)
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
