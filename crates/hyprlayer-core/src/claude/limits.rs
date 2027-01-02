use crate::contract::rules::RuleTarget;
use crate::contract::support::{AgentLimit, LimitSupport};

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
