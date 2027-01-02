pub use hyprlayer_models::agent::Harness;
use hyprlayer_models::agent::{PermissionMode, Stage};

pub(crate) use crate::claude::helpers::push_unique;
pub use crate::claude::helpers::{
    HelperGuardVerdict, INLINE_AGENTS_MAX_UNIX, INLINE_AGENTS_MAX_WIN, ResolvedHelper,
    attach_guard_hook, helper_guard_hook_entry, inline_agents_limit, is_windows_batch_command,
    pack_inline_agents,
};
pub use crate::contract::*;

use crate::error::{CoreError, Result};

pub const fn support(harness: Harness) -> &'static Support {
    match harness {
        Harness::Claude => &crate::claude::support::SUPPORT,
        Harness::Codex => &crate::codex::support::SUPPORT,
        Harness::Antigravity => &crate::antigravity::support::SUPPORT,
        Harness::Opencode => &crate::opencode::support::SUPPORT,
    }
}

pub fn all_stage_prompts() -> [&'static StagePrompts; 4] {
    Harness::ALL.map(|h| &support(h).prompts)
}

pub const fn lead_support(harness: Harness) -> LeadSupport {
    support(harness).lead
}

pub const fn binary_kind(harness: Harness) -> crate::process::binaries::BinaryKind {
    use crate::process::binaries::BinaryKind;
    match harness {
        Harness::Claude => BinaryKind::Claude,
        Harness::Codex => BinaryKind::Codex,
        Harness::Antigravity => BinaryKind::Antigravity,
        Harness::Opencode => BinaryKind::OpenCode,
    }
}

pub fn provider_model_defaults(
    harness: Harness,
    own: crate::settings::LeadModelSettings,
    providers: &crate::settings::ProviderSettings,
) -> crate::settings::LeadModelSettings {
    let (model, effort) = if harness.supports_lead() && lead_support(harness).has_dynamic_models {
        let saved = providers.saved(harness, crate::settings::OpencodeDefault::OwnOnly);
        (saved.preferred_model(), saved.effort.map(str::to_string))
    } else {
        (None, None)
    };
    crate::settings::LeadModelSettings {
        model: own.model.or(model),
        effort: own.effort.or(effort),
    }
}

pub fn lead_guard(harness: Harness) -> Option<&'static dyn StructuredLeadGuard> {
    match harness {
        Harness::Antigravity => Some(crate::antigravity::lead_guard::GUARD),
        Harness::Claude | Harness::Codex | Harness::Opencode => None,
    }
}

pub const fn lead_too_old_code(harness: Harness) -> &'static str {
    harness.lead_too_old_code()
}

pub fn check_lead_version(harness: Harness, found: Option<[u64; 3]>) -> Result<()> {
    let Some(min) = lead_support(harness).min_version else {
        return Ok(());
    };
    if found.is_some_and(|v| v >= min) {
        return Ok(());
    }
    let dotted = |[major, minor, patch]: [u64; 3]| format!("{major}.{minor}.{patch}");
    Err(CoreError::LeadTooOld {
        harness,
        found: found.map(dotted),
        min: dotted(min),
    })
}

pub fn permission_change_in_place(
    harness: Harness,
    is_lead: bool,
    stage: Stage,
    from: PermissionMode,
    to: PermissionMode,
) -> bool {
    (support(harness).mode_in_place)(stage, is_lead, from, to)
}

pub fn limit_support(harness: Harness, limit: AgentLimit<'_>) -> LimitSupport {
    (support(harness).limits)(limit)
}

pub fn rule_supported_on(target: &RuleTarget, harness: Harness) -> bool {
    limit_support(
        harness,
        AgentLimit::Rule {
            target,
            action: AgentRuleAction::Deny,
        },
    )
    .is_supported()
}

pub fn validate_and_normalize_rules(
    rules: &[AgentRule],
    harness: Harness,
    agent_name: &str,
) -> Result<Vec<crate::agent_protections::NormalizedRule>> {
    crate::agent_protections::validate_and_normalize_rules_with(
        rules,
        harness,
        agent_name,
        support(harness).limits,
    )
}

pub fn check_provider_protections(
    agent_name: &str,
    policy: &crate::agent_protections::ProtectionPolicy,
    harness: Harness,
    server_os: &str,
) -> Result<Vec<crate::agent_protections::NormalizedRule>> {
    check_provider_protections_for_mode(agent_name, policy, harness, None, server_os)
}

pub fn check_provider_protections_for_mode(
    agent_name: &str,
    policy: &crate::agent_protections::ProtectionPolicy,
    harness: Harness,
    permission_mode: Option<PermissionMode>,
    server_os: &str,
) -> Result<Vec<crate::agent_protections::NormalizedRule>> {
    crate::agent_protections::check_provider_protections_with(
        agent_name,
        policy,
        harness,
        permission_mode,
        server_os,
        support(harness).limits,
    )
}

pub fn check_agent_limits_for_mode(
    agent_name: &str,
    policy: &crate::agent_protections::ProtectionPolicy,
    caps: crate::agent_protections::WorkshopCapabilities,
    harness: Harness,
    permission_mode: Option<PermissionMode>,
    server_os: &str,
) -> Result<Vec<crate::agent_protections::NormalizedRule>> {
    crate::agent_protections::check_agent_limits_with(
        agent_name,
        policy,
        caps,
        harness,
        permission_mode,
        server_os,
        support(harness).limits,
    )
}

pub fn shell_dialect_for_tool(
    harness: Option<Harness>,
    tool_name: &str,
    windows: bool,
) -> crate::shell::ShellDialect {
    let reading = harness.map_or(ShellReading::DEFAULT, |h| support(h).shell_reading);
    crate::agent_protections::shell_dialect_for_reading(reading, tool_name, windows)
}

pub fn evaluate_rules_for_harness(
    rules: &[AgentRule],
    tool_name: &str,
    tool_input: Option<&serde_json::Value>,
    cwd: &std::path::Path,
    live_mode: Option<PermissionMode>,
    harness: Option<Harness>,
) -> Option<crate::agent_protections::RuleVerdict> {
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

pub fn evaluate_rules_for_harness_on_platform(
    rules: &[AgentRule],
    tool_name: &str,
    tool_input: Option<&serde_json::Value>,
    cwd: &std::path::Path,
    live_mode: Option<PermissionMode>,
    harness: Option<Harness>,
    windows: bool,
) -> Option<crate::agent_protections::RuleVerdict> {
    let reading = harness.map_or(ShellReading::DEFAULT, |h| support(h).shell_reading);
    crate::agent_protections::evaluate_rules_for_reading_on_platform(
        rules, tool_name, tool_input, cwd, live_mode, reading, windows,
    )
}

pub const fn hook_support(harness: Harness) -> &'static HookSupport {
    &support(harness).hooks
}

pub fn tool_image_roots(
    harness: Harness,
    paths: &crate::env::RuntimePaths,
    session_id: &str,
) -> Vec<std::path::PathBuf> {
    match harness {
        Harness::Claude => vec![paths.claude_config_dir.clone()],
        Harness::Codex => vec![
            crate::runtime::lead_dirs::codex_home(&paths.app_data_dir, session_id),
            crate::runtime::lead_dirs::codex_sign_in_home(&paths.app_data_dir),
            paths.codex_home.clone(),
        ],
        Harness::Opencode => vec![paths.app_data_dir.join("opencode/opencode/opencode.db")],
        Harness::Antigravity => Vec::new(),
    }
}

pub fn terminal_by_engine(engine_id: &str) -> Option<(Harness, &'static TerminalSupport)> {
    Harness::ALL.into_iter().find_map(|harness| {
        let terminal = &support(harness).terminal;
        (terminal.engine_id == engine_id).then_some((harness, terminal))
    })
}

pub(crate) use crate::claude::terminal::TerminalHelperInputs;

pub(crate) fn assemble_terminal_helper_args(
    harness: Harness,
    input: TerminalHelperInputs<'_>,
    argv: &mut Vec<String>,
    write_policy: &mut dyn FnMut(&str, &[u8]) -> std::io::Result<std::path::PathBuf>,
) -> Vec<String> {
    match harness {
        Harness::Claude => crate::claude::terminal::assemble_helper_args(input, argv, write_policy),
        Harness::Codex | Harness::Opencode | Harness::Antigravity => Vec::new(),
    }
}
