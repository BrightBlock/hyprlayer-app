use crate::contract::support::{LeadRemoteControl, LeadSignIn, LeadSupport};

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: None,
        remote_control: LeadRemoteControl::Hidden,
        sign_in: LeadSignIn::None,
        prompt_notes: None,
        has_dynamic_models: true,
    }
}
