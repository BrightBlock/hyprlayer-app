use std::time::Duration;

use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport};

use super::guard;

pub const MIN_LEAD_VERSION: [u64; 3] = [1, 6, 7];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::ShownUnavailable,
        sign_in: LeadSignIn::TerminalCommand("agy login"),
        prompt_notes: Some(include_str!("../lead_antigravity.md")),
        has_dynamic_models: true,
    }
}

pub fn lead_guard_watchdog() -> Option<(Duration, String)> {
    guard::lead_guard_watchdog()
}

pub fn format_lead_guard_output(refusal: Option<&str>) -> Option<String> {
    guard::format_lead_guard_output(refusal)
}
