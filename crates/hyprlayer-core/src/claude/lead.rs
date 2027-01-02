use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport, ModelPick};

pub const MIN_LEAD_VERSION: [u64; 3] = [2, 1, 295];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        supported: true,
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::Supported,
        sign_in: LeadSignIn::TerminalCommand("claude auth login"),
        prompt_notes: None,
        has_dynamic_models: false,
    }
}

pub const fn remote_control_refusal() -> Option<&'static str> {
    None
}

pub fn default_lead_model(own: ModelPick, _provider: ModelPick) -> ModelPick {
    own
}
