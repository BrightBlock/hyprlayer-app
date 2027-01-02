use crate::agent::{LeadRemoteControl, LeadSignIn, LeadSupport, ModelPick};

pub const MIN_LEAD_VERSION: [u64; 3] = [1, 6, 7];

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        supported: true,
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::ShownUnavailable,
        sign_in: LeadSignIn::TerminalCommand("agy login"),
        prompt_notes: Some(include_str!("../lead_antigravity.md")),
        has_dynamic_models: true,
    }
}

pub const fn remote_control_refusal() -> Option<&'static str> {
    Some("Antigravity can't share a chat that runs inside Hyprlayer yet.")
}

pub fn default_lead_model(own: ModelPick, provider: ModelPick) -> ModelPick {
    ModelPick {
        model: own.model.or(provider.model),
        effort: own.effort.or(provider.effort),
    }
}
