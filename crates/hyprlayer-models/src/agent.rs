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

    pub const fn has_own_process(self) -> bool {
        match self {
            Harness::Claude | Harness::Codex | Harness::Antigravity => true,
            Harness::Opencode => false,
        }
    }

    pub const fn takes_mode(self, mode: PermissionMode) -> bool {
        match self {
            Harness::Claude | Harness::Codex | Harness::Antigravity => true,
            Harness::Opencode => !matches!(mode, PermissionMode::Auto),
        }
    }

    pub const fn title_model(self) -> &'static str {
        match self {
            Harness::Claude | Harness::Opencode => "claude:haiku",
            Harness::Codex => "codex:gpt-5.4-mini",
            Harness::Antigravity => "antigravity:gemini-helium",
        }
    }

    pub const fn agent_file_ext(self) -> &'static str {
        match self {
            Harness::Codex => "toml",
            Harness::Claude | Harness::Opencode | Harness::Antigravity => "md",
        }
    }

    pub const fn linked_by(self) -> LinkedBy {
        match self {
            Harness::Claude | Harness::Codex => LinkedBy::Platform,
            Harness::Opencode | Harness::Antigravity => LinkedBy::BothRequired,
        }
    }

    pub const fn full_name(self) -> &'static str {
        match self {
            Harness::Claude => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Opencode => "OpenCode",
            Harness::Antigravity => "Antigravity",
        }
    }

    pub const fn budget_unit(self) -> BudgetUnit {
        match self {
            Harness::Claude | Harness::Opencode => BudgetUnit::Usd,
            Harness::Codex | Harness::Antigravity => BudgetUnit::Tokens,
        }
    }

    pub const fn caps_own_spend(self) -> bool {
        match self {
            Harness::Claude => true,
            Harness::Codex | Harness::Opencode | Harness::Antigravity => false,
        }
    }

    pub const fn subagents_report_back(self) -> bool {
        match self {
            Harness::Claude => true,
            Harness::Codex | Harness::Opencode | Harness::Antigravity => false,
        }
    }

    pub const fn asks_before_app_tools(self) -> bool {
        match self {
            Harness::Claude | Harness::Opencode | Harness::Antigravity => true,
            Harness::Codex => false,
        }
    }

    pub const fn wraps_shell_calls(self) -> bool {
        match self {
            Harness::Codex => true,
            Harness::Claude | Harness::Opencode | Harness::Antigravity => false,
        }
    }

    pub const fn is_new(self) -> bool {
        match self {
            Harness::Antigravity => true,
            Harness::Claude | Harness::Codex | Harness::Opencode => false,
        }
    }

    pub const fn install_page(self) -> (&'static str, &'static str) {
        match self {
            Harness::Claude => ("claude.ai", "https://claude.ai/code"),
            Harness::Codex => (
                "developers.openai.com",
                "https://developers.openai.com/codex/cli",
            ),
            Harness::Opencode => ("opencode.ai", "https://opencode.ai"),
            Harness::Antigravity => ("antigravity.google", "https://antigravity.google"),
        }
    }

    pub const fn unsupported_version_note(self) -> Option<&'static str> {
        match self {
            Harness::Opencode => {
                Some("Hyprlayer runs OpenCode 2. Install @opencode/cli 2.4 or later.")
            }
            Harness::Claude | Harness::Codex | Harness::Antigravity => None,
        }
    }

    pub fn from_default_setting(value: Option<&str>) -> Self {
        match value {
            Some("opencode" | "ollama") => Harness::Opencode,
            Some("codex") => Harness::Codex,
            Some("antigravity") => Harness::Antigravity,
            _ => Harness::Claude,
        }
    }

    pub const fn pick_follows_row(self) -> bool {
        match self {
            Harness::Opencode => true,
            Harness::Claude | Harness::Codex | Harness::Antigravity => false,
        }
    }

    pub fn model_vendor<'a>(self, model: Option<&'a str>) -> Option<&'a str> {
        match self {
            Harness::Claude => Some("claude"),
            Harness::Codex => Some("codex"),
            Harness::Antigravity => Some("antigravity"),
            Harness::Opencode => model
                .and_then(|m| m.split('/').next())
                .filter(|p| !p.is_empty()),
        }
    }

    pub const fn relaunches_on_model_switch(self) -> bool {
        match self {
            Harness::Claude => true,
            Harness::Codex | Harness::Opencode | Harness::Antigravity => false,
        }
    }

    pub const fn takes_permission_mode(self) -> bool {
        match self {
            Harness::Claude | Harness::Codex | Harness::Antigravity => true,
            Harness::Opencode => false,
        }
    }

    pub const fn stop_cancels_asks(self) -> bool {
        match self {
            Harness::Opencode | Harness::Antigravity => true,
            Harness::Claude | Harness::Codex => false,
        }
    }

    // WHY: agy's session/cancel kills running commands, so its chat has no send that cuts the turn.
    pub const fn can_cut_turn(self) -> bool {
        match self {
            Harness::Claude | Harness::Codex | Harness::Opencode => true,
            Harness::Antigravity => false,
        }
    }

    pub const fn withdraw(self) -> Withdraw {
        match self {
            Harness::Claude | Harness::Opencode => Withdraw::Always,
            Harness::Codex => Withdraw::WithSendNow,
            Harness::Antigravity => Withdraw::Never,
        }
    }

    // WHY: codex opens no follow-up turn when a background task ends, so the wait ends with the task.
    pub const fn follows_up_on_tasks(self) -> bool {
        match self {
            Harness::Claude | Harness::Opencode | Harness::Antigravity => true,
            Harness::Codex => false,
        }
    }

    // WHY: claude compacts at a limit below its model's window, so a share of the window contradicts its own percent.
    pub const fn compacts_below_window(self) -> bool {
        match self {
            Harness::Claude | Harness::Antigravity => true,
            Harness::Codex | Harness::Opencode => false,
        }
    }

    pub fn skill_sigil(self, model: Option<&str>) -> &'static str {
        match self {
            Harness::Claude | Harness::Antigravity => "/",
            Harness::Codex => "$",
            Harness::Opencode => {
                let claude_family = model.is_some_and(|m| {
                    let id = m.to_lowercase();
                    id.starts_with("anthropic/") || id.contains("claude")
                });
                if claude_family { "/" } else { "$" }
            }
        }
    }

    pub const fn gets_control_plugin(self) -> bool {
        match self {
            Harness::Claude | Harness::Codex | Harness::Antigravity => true,
            Harness::Opencode => false,
        }
    }

    pub const fn runs_command_files(self) -> bool {
        match self {
            Harness::Claude | Harness::Opencode | Harness::Antigravity => true,
            Harness::Codex => false,
        }
    }

    pub const fn runs_helper_agents(self) -> bool {
        match self {
            Harness::Claude => true,
            Harness::Codex | Harness::Opencode | Harness::Antigravity => false,
        }
    }

    pub const fn is_optional_binary(self) -> bool {
        match self {
            Harness::Claude => false,
            Harness::Codex | Harness::Opencode | Harness::Antigravity => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkedBy {
    Platform,
    BothRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetUnit {
    Usd,
    Tokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdraw {
    Always,
    WithSendNow,
    Never,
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
