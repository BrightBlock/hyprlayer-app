use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport, ModelPick};

pub const MIN_LEAD_VERSION: [u64; 3] = [0, 174, 0];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        supported: true,
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::Hidden,
        sign_in: LeadSignIn::InAppFlow,
        prompt_notes: None,
        has_dynamic_models: true,
    }
}

pub const fn remote_control_refusal() -> Option<&'static str> {
    None
}

pub fn default_lead_model(own: ModelPick, provider: ModelPick) -> ModelPick {
    ModelPick {
        model: own.model.or(provider.model),
        effort: own.effort.or(provider.effort),
    }
}
