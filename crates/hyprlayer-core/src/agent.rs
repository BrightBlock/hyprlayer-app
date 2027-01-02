pub use hyprlayer_models::agent::Harness;
use hyprlayer_models::agent::{PermissionMode, Stage};

pub use crate::contract::*;

use crate::antigravity::AgyPosture;
use crate::error::{CoreError, Result};

pub const fn support(harness: Harness) -> &'static Support {
    match harness {
        Harness::Claude => &crate::claude::support::SUPPORT,
        Harness::Codex => &crate::codex::support::SUPPORT,
        Harness::Antigravity => &crate::antigravity::support::SUPPORT,
        Harness::Opencode => &crate::opencode::support::SUPPORT,
    }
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
    let (model, effort) = match harness {
        Harness::Codex => (
            providers.codex.preferred_model(),
            providers.codex.default_effort.clone(),
        ),
        Harness::Antigravity => (
            providers.antigravity.preferred_model(),
            providers.antigravity.default_effort.clone(),
        ),
        Harness::Claude | Harness::Opencode => (None, None),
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
    match harness {
        Harness::Claude => true,
        Harness::Antigravity => {
            if is_lead {
                !AgyPosture::for_lead(from).needs_relaunch(AgyPosture::for_lead(to))
            } else {
                !AgyPosture::for_stage(stage, from).needs_relaunch(AgyPosture::for_stage(stage, to))
            }
        }
        Harness::Codex | Harness::Opencode => false,
    }
}

pub fn limit_support(harness: Harness, limit: AgentLimit<'_>) -> LimitSupport {
    (support(harness).limits)(limit)
}

pub const fn hook_support(harness: Harness) -> &'static HookSupport {
    &support(harness).hooks
}
