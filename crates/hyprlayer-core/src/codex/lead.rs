use crate::contract::support::{LeadRemoteControl, LeadSignIn, LeadSupport};

pub const MIN_LEAD_VERSION: [u64; 3] = [0, 174, 0];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::Hidden,
        sign_in: LeadSignIn::InAppFlow,
        prompt_notes: Some(include_str!("lead_notes.md")),
        has_dynamic_models: true,
    }
}
