use crate::contract::rules::RuleTarget;
use crate::contract::support::{AgentLimit, LimitSupport};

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
        AgentLimit::Tools
        | AgentLimit::AutoMode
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
