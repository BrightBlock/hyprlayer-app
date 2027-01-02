use std::time::Duration;

use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport};

pub const MIN_LEAD_VERSION: [u64; 3] = [2, 1, 295];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::Supported,
        sign_in: LeadSignIn::TerminalCommand("claude auth login"),
        prompt_notes: None,
        has_dynamic_models: false,
    }
}

pub fn lead_guard_watchdog() -> Option<(Duration, String)> {
    None
}

pub fn format_lead_guard_output(_refusal: Option<&str>) -> Option<String> {
    None
}
