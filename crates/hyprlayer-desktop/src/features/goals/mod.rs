//! Goals: the sheet that starts, edits and extends one (`GoalSheet.tsx`), opened as a `goal` tab.

pub(crate) mod aside;
pub(crate) mod checks;
pub(crate) mod display;
pub(crate) mod notice;
pub(crate) mod session_goal;
pub(crate) mod sheet;
mod view;

use gpui::App;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_models::{GoalSource, GoalSpec, Harness, PermissionMode, Stage};
use hyprlayer_proto::Features;
use serde::{Deserialize, Serialize};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_tab: Option<u32>,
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
    pub fn from_settings(settings: Option<&AppSettings>, antigravity_supported: bool) -> Self {
        let providers = settings.map(|s| &s.providers);
        let features = Features {
            antigravity_harness: antigravity_supported,
            ..Features::default()
        };
        let raw = providers
            .and_then(|p| p.default_harness.as_deref())
            .map(Harness::parse)
            .unwrap_or_default();
        let harness = Harness::parse(features.or_claude(raw.as_str()));
        let plan_mode = providers.is_some_and(|p| p.claude.default_plan_mode);
        Self {
            harness,
            model: providers.and_then(|p| p.default_model(harness)),
            effort: default_effort(settings, harness),
            permission: plan_mode.then_some(PermissionMode::Plan),
        }
    }
}

pub fn default_effort(settings: Option<&AppSettings>, harness: Harness) -> Option<String> {
    settings?
        .providers
        .saved(harness, hyprlayer_core::settings::OpencodeDefault::OwnOnly)
        .effort
        .filter(|e| !e.is_empty())
        .map(str::to_string)
}

pub fn harnesses(features: &Features) -> Vec<Harness> {
    Harness::ALL
        .into_iter()
        .filter(|h| features.supports_harness(h.as_str()))
        .collect()
}

pub use crate::format::harness_short_name as harness_label;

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
