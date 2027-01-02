use std::time::Duration;

use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport};

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: None,
        remote_control: LeadRemoteControl::Hidden,
        sign_in: LeadSignIn::None,
        prompt_notes: None,
        has_dynamic_models: true,
    }
}

pub fn lead_guard_watchdog() -> Option<(Duration, String)> {
    None
}

pub fn format_lead_guard_output(_refusal: Option<&str>) -> Option<String> {
    None
}
