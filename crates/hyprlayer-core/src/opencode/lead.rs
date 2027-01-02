use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport, ModelPick};

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        supported: false,
        min_version: None,
        remote_control: LeadRemoteControl::Hidden,
        sign_in: LeadSignIn::None,
        prompt_notes: None,
        has_dynamic_models: true,
    }
}

pub const fn remote_control_refusal() -> Option<&'static str> {
    None
}

pub fn default_lead_model(own: ModelPick, _provider: ModelPick) -> ModelPick {
    own
}
