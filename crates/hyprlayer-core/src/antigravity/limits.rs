use crate::agent_protections::AgentLimitConfig;
use crate::contract::rules::RuleTarget;
use crate::contract::support::{AgentLimit, LimitSupport, ToolEnforcement};

pub fn limit_support(limit: AgentLimit<'_>) -> LimitSupport {
    match limit {
        AgentLimit::Mcp
        | AgentLimit::SkillsPreload
        | AgentLimit::RestrictSkills
        | AgentLimit::Delegates
        | AgentLimit::DelegatesToggle
        | AgentLimit::Memory => LimitSupport::disabled("Not on Antigravity"),
        AgentLimit::NetworkOff { .. } => LimitSupport::disabled_and_refused(
            "Not on Antigravity",
            "Antigravity can't keep this agent offline",
        ),
        AgentLimit::OutsideWorktree { .. } => LimitSupport::disabled_and_refused(
            "Not on Antigravity",
            "Antigravity can't keep this agent in the worktree",
        ),
        AgentLimit::Rule { target, .. } if !rule_supported(target) => LimitSupport::UNSUPPORTED,
        AgentLimit::Tools => LimitSupport::SupportedWith(ToolEnforcement::AtCallTime),
        AgentLimit::AutoMode | AgentLimit::SandboxDefaultMode | AgentLimit::Rule { .. } => {
            LimitSupport::Supported
        }
    }
}

pub fn tool_restrictions(limits: &AgentLimitConfig) -> (Option<Vec<String>>, Vec<String>) {
    let allowed = (limits.tools_explicit || !limits.tools.is_empty()).then(|| {
        limits
            .tools
            .iter()
            .map(|t| {
                t.split_once('(')
                    .map(|(base, _)| base.trim().to_string())
                    .unwrap_or_else(|| t.clone())
            })
            .filter(|t| !t.is_empty())
            .collect()
    });
    let disallowed = limits
        .disallowed_tools
        .iter()
        .filter(|t| !t.contains('('))
        .cloned()
        .collect();
    (allowed, disallowed)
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
                        | "Glob"
                        | "Grep"
                        | "WebFetch"
                        | "WebSearch"
                        | "Agent"
                        | "Task"
                )
        }
    }
}
