use std::time::Duration;

use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport};

pub const MIN_LEAD_VERSION: [u64; 3] = [0, 174, 0];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::Hidden,
        sign_in: LeadSignIn::InAppFlow,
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
