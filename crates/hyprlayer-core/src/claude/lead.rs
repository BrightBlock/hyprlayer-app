use crate::contract::support::{LeadRemoteControl, LeadSignIn, LeadSupport};

pub const MIN_LEAD_VERSION: [u64; 3] = [2, 1, 295];
// WHY: today's auto window on 1M models, pinned because claude may change what auto means; the person's CLAUDE_CODE_AUTO_COMPACT_WINDOW still wins.
pub const AUTO_COMPACT_WINDOW: u32 = 400_000;

pub const fn lead_support() -> LeadSupport {
    LeadSupport {
        min_version: Some(MIN_LEAD_VERSION),
        remote_control: LeadRemoteControl::Supported,
        sign_in: LeadSignIn::TerminalCommand("claude auth login"),
        prompt_notes: None,
        has_dynamic_models: false,
    }
}
