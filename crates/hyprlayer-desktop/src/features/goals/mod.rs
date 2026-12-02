//! Goals: the sheet that starts, edits and extends one (`GoalSheet.tsx`), opened as a `goal` tab.

pub mod checks;
pub mod notice;
pub mod sheet;
mod view;

use gpui::App;
use hyprlayer_core::settings::{AppSettings, ProviderSettings};
use hyprlayer_models::{Goal, GoalSource, GoalSpec, Harness, PermissionMode, Stage};
use serde::{Deserialize, Serialize};

use crate::features::session::rows::format_tokens;
use crate::format::format_usd;
use crate::services::Services;
use crate::tabs::kinds;
use crate::tabs::tree::TabSpec;

pub const KIND: &str = "goal";

pub fn register(services: Services, cx: &mut App) {
    kinds::register(KIND, view::GoalKind(services), cx);
}

/// Where a started goal runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    NewSession {
        stage: Stage,
        #[serde(default)]
        attached: Vec<String>,
    },
    Session {
        id: String,
    },
}

/// `GoalSheetRequest` in start mode. A `spec` skips `derive_goal`, so a caller that already
/// derived one keeps its scope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRequest {
    pub source: GoalSource,
    /// The composer's draft, which `derive_goal` turns into the objective.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub phases: Vec<String>,
    #[serde(default)]
    pub manual: Option<Vec<String>>,
    #[serde(default)]
    pub spec: Option<GoalSpec>,
    pub target: Target,
    /// The validation's findings `derive_goal` turns into the goal; the key is persisted, so empty is omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    /// Adds the plan's Validation check to the sheet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub with_validation: bool,
}

/// A goal tab's key: the whole request, so a relaunch rebuilds the sheet from it.
#[derive(Clone, Debug, PartialEq)]
pub enum GoalRequest {
    Start(Box<StartRequest>),
    Edit(String),
    Extend(String),
}

impl GoalRequest {
    pub fn key(&self) -> String {
        match self {
            Self::Start(start) => serde_json::to_string(start).unwrap_or_default(),
            Self::Edit(id) => format!("edit:{id}"),
            Self::Extend(id) => format!("extend:{id}"),
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        if let Some(id) = key.strip_prefix("edit:") {
            return Some(Self::Edit(id.to_string()));
        }
        if let Some(id) = key.strip_prefix("extend:") {
            return Some(Self::Extend(id.to_string()));
        }
        serde_json::from_str(key).ok().map(Self::Start)
    }

    pub fn title(&self) -> &'static str {
        match self {
            Self::Start(_) => "Start a goal",
            Self::Edit(_) => "Edit goal",
            Self::Extend(_) => "Extend goal",
        }
    }

    pub fn tab(&self) -> TabSpec {
        TabSpec {
            kind: KIND.into(),
            key: Some(self.key()),
            title: self.title().into(),
            ..Default::default()
        }
    }
}

/// What a new session launches with when the user picks nothing: the server takes the harness
/// as given (Claude when absent), so it is always sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub harness: Harness,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission: Option<PermissionMode>,
}

impl Launch {
    pub fn from_settings(settings: Option<&AppSettings>) -> Self {
        let providers = settings.map(|s| &s.providers);
        let harness = providers
            .and_then(|p| p.default_harness.as_deref())
            .map(Harness::parse)
            .unwrap_or_default();
        // Claude's plan-mode default applies on every harness, as `newChatLaunchArgs` has it.
        let plan_mode = providers.is_some_and(|p| p.claude.default_plan_mode);
        Self {
            harness,
            model: providers.and_then(|p| p.default_model(harness)),
            effort: default_effort(settings, harness),
            permission: plan_mode.then_some(PermissionMode::Plan),
        }
    }
}

/// Settings' effort for `harness`, unclamped: the per-model clamp needs the webview's catalog.
pub fn default_effort(settings: Option<&AppSettings>, harness: Harness) -> Option<String> {
    let providers = &settings?.providers;
    let effort = match harness {
        Harness::Claude => &providers.claude.default_effort,
        Harness::Codex => &providers.codex.default_effort,
        Harness::Opencode => return None,
    };
    effort.clone().filter(|e| !e.is_empty())
}

/// A Claude model as claude's `--model` takes it; Settings stores the desktop catalog's key.
pub fn claude_flag(key: &str) -> Option<String> {
    let mut providers = ProviderSettings::default();
    providers.claude.default_model = Some(key.to_string());
    providers.default_model(Harness::Claude)
}

pub const HARNESSES: [Harness; 3] = [Harness::Claude, Harness::Codex, Harness::Opencode];

pub fn harness_label(harness: Harness) -> &'static str {
    match harness {
        Harness::Claude => "Claude",
        Harness::Codex => "Codex",
        Harness::Opencode => "OpenCode",
    }
}

pub const PERMISSIONS: [PermissionMode; 6] = [
    PermissionMode::Default,
    PermissionMode::AcceptEdits,
    PermissionMode::Plan,
    PermissionMode::Auto,
    PermissionMode::DontAsk,
    PermissionMode::BypassPermissions,
];

pub fn permission_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "Ask each time",
        PermissionMode::AcceptEdits => "Accept edits",
        PermissionMode::Plan => "Plan only",
        PermissionMode::Auto => "Auto",
        PermissionMode::DontAsk => "Don't ask",
        PermissionMode::BypassPermissions => "Bypass permissions",
    }
}

pub fn stage_permission(stage: Stage) -> PermissionMode {
    hyprlayer_core::pipeline::policy_for(stage).permission_mode
}

/// `goalSpent`, in the goal's own budget unit.
pub fn goal_spent(goal: &Goal) -> String {
    match goal.limits.max_cost_usd {
        Some(_) => format_usd(goal.spent_cost_usd),
        None => format!("{} tokens", format_tokens(goal.spent_tokens)),
    }
}
