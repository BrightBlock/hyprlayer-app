use hyprlayer_models::Harness;

pub const LEAD_HARNESSES: [(Harness, &str); 2] =
    [(Harness::Claude, "Claude"), (Harness::Codex, "Codex")];

pub const SWITCH_NOTE: &str = "Switching keeps the conversation.";

pub fn effective_harness(stored: Option<Harness>) -> Harness {
    match stored {
        Some(Harness::Codex) => Harness::Codex,
        _ => Harness::Claude,
    }
}

pub fn parse_lead_harness(raw: &str) -> Option<Harness> {
    match raw {
        "claude" => Some(Harness::Claude),
        "codex" => Some(Harness::Codex),
        _ => None,
    }
}

pub fn short_label(harness: Harness) -> &'static str {
    match harness {
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
        Harness::Antigravity => "Antigravity",
        Harness::Claude => "Claude",
    }
}
