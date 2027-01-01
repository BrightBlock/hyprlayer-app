pub use hyprlayer_client::setup::{
    effective_lead_harness as effective_harness, lead_harnesses, parse_lead_harness,
};
use hyprlayer_models::Harness;

pub const SWITCH_NOTE: &str = "Switching keeps the conversation.";

pub fn short_label(harness: Harness) -> &'static str {
    match harness {
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
        Harness::Antigravity => "Antigravity",
        Harness::Claude => "Claude",
    }
}

pub fn lead_options(antigravity_lead: bool) -> Vec<(&'static str, &'static str)> {
    lead_harnesses(antigravity_lead)
        .iter()
        .map(|h| (h.as_str(), short_label(*h)))
        .collect()
}
