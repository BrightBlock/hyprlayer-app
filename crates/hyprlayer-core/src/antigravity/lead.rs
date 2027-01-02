use crate::contract::support::{LeadRemoteControl, LeadSignIn, LeadSupport};

pub const MIN_LEAD_VERSION: [u64; 3] = [1, 6, 7];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::ShownUnavailable,
        sign_in: LeadSignIn::TerminalCommand("agy login"),
        prompt_notes: Some(include_str!("lead_notes.md")),
        has_dynamic_models: true,
    }
}
