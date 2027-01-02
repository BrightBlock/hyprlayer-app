use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    #[default]
    Claude,
    Opencode,
    Codex,
    Antigravity,
}

impl Harness {
    pub const ALL: [Harness; 4] = [
        Harness::Claude,
        Harness::Codex,
        Harness::Antigravity,
        Harness::Opencode,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Opencode => "opencode",
            Harness::Codex => "codex",
            Harness::Antigravity => "antigravity",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Harness::Claude => "Claude",
            Harness::Opencode => "OpenCode",
            Harness::Codex => "Codex",
            Harness::Antigravity => "Antigravity",
        }
    }

    pub fn parse_strict(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(Harness::Claude),
            "opencode" => Some(Harness::Opencode),
            "codex" => Some(Harness::Codex),
            "antigravity" | "agy" => Some(Harness::Antigravity),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Self {
        Self::parse_strict(s).unwrap_or(Harness::Claude)
    }

    pub fn supports_lead(self) -> bool {
        match self {
            Harness::Claude | Harness::Codex | Harness::Antigravity => true,
            Harness::Opencode => false,
        }
    }

    pub const fn lead_too_old_code(self) -> &'static str {
        match self {
            Harness::Codex => "lead_codex_guard",
            Harness::Claude | Harness::Antigravity | Harness::Opencode => "binary_too_old",
        }
    }

    pub fn lead_harnesses() -> impl Iterator<Item = Harness> {
        Self::ALL.into_iter().filter(|h| h.supports_lead())
    }

    pub fn requires_compat_engine_field(self) -> bool {
        match self {
            Harness::Antigravity => true,
            Harness::Claude | Harness::Codex | Harness::Opencode => false,
        }
    }

    pub fn supports_effort_pick(self) -> bool {
        match self {
            Harness::Claude | Harness::Codex | Harness::Antigravity => true,
            Harness::Opencode => false,
        }
    }

    pub fn pick_keys(self) -> (&'static str, Option<&'static str>) {
        match self {
            Harness::Claude => ("model", Some("effort")),
            Harness::Codex => ("codex_model", Some("codex_effort")),
            Harness::Antigravity => ("antigravity_model", Some("antigravity_effort")),
            Harness::Opencode => ("opencode_model", None),
        }
    }

    pub fn lead_list_label() -> String {
        let names: Vec<&'static str> = Self::lead_harnesses().map(Self::display_name).collect();
        match names.as_slice() {
            [] => String::new(),
            [only] => (*only).to_string(),
            [first, second] => format!("{first} or {second}"),
            [head @ .., last] => format!("{}, or {last}", head.join(", ")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentProtectionKind {
    Network,
    OutsideWorktree,
    Rule,
}

impl AgentProtectionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::OutsideWorktree => "outside_worktree",
            Self::Rule => "rule",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Network => "no network",
            Self::OutsideWorktree => "stay in the worktree",
            Self::Rule => "rules",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    Auto,
    DontAsk,
    BypassPermissions,
}

impl PermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionMode::Default => "default",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Plan => "plan",
            PermissionMode::Auto => "auto",
            PermissionMode::DontAsk => "dontAsk",
            PermissionMode::BypassPermissions => "bypassPermissions",
        }
    }

    pub fn try_parse(s: &str) -> Option<Self> {
        match s {
            "default" => Some(PermissionMode::Default),
            "acceptEdits" => Some(PermissionMode::AcceptEdits),
            "plan" => Some(PermissionMode::Plan),
            "auto" => Some(PermissionMode::Auto),
            "dontAsk" => Some(PermissionMode::DontAsk),
            "bypassPermissions" => Some(PermissionMode::BypassPermissions),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Research,
    Plan,
    Implement,
    Validate,
    Commit,
    Ship,
    Revise,
    General,
}

impl Stage {
    pub fn try_parse(s: &str) -> Option<Stage> {
        match s {
            "general" => Some(Stage::General),
            "research" => Some(Stage::Research),
            "plan" => Some(Stage::Plan),
            "implement" => Some(Stage::Implement),
            "validate" => Some(Stage::Validate),
            "commit" => Some(Stage::Commit),
            "ship" => Some(Stage::Ship),
            "revise" => Some(Stage::Revise),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Stage {
        Stage::try_parse(s).unwrap_or(Stage::General)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Stage::General => "general",
            Stage::Research => "research",
            Stage::Plan => "plan",
            Stage::Implement => "implement",
            Stage::Validate => "validate",
            Stage::Commit => "commit",
            Stage::Ship => "ship",
            Stage::Revise => "revise",
        }
    }

    pub fn command(self) -> Option<&'static str> {
        match self {
            Stage::Research => Some("/research_codebase"),
            Stage::Plan => Some("/create_plan"),
            Stage::Implement => Some("/implement_plan"),
            Stage::Validate => Some("/validate_plan"),
            Stage::Commit => Some("/commit"),
            Stage::General | Stage::Ship | Stage::Revise => None,
        }
    }
}
