//! Pure status-bar session control snapshot and menu types shared between the status bar
//! cluster and terminal-agent controls.

use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::{Harness, PermissionMode};
use hyprlayer_ui::brand::Brand;
use serde_json::{Value, json};

use crate::catalog::Tier;
use crate::format::format_tokens;

/// `OptionMenuItem`; `disabled` holds the reason.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub key: String,
    pub label: String,
    pub hint: Option<String>,
    pub brand: Option<Brand>,
    pub disabled: Option<String>,
    pub accent: bool,
    pub danger: bool,
}

impl Item {
    pub fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            hint: None,
            brand: None,
            disabled: None,
            accent: false,
            danger: false,
        }
    }

    pub fn tier(t: Tier) -> Self {
        Self::new(t.key, t.label)
    }
}

/// `OptionMenuGroup`: one harness's rows, and its "More models" fold.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub key: &'static str,
    pub label: &'static str,
    pub brand: Brand,
    pub items: Vec<Item>,
    pub more: Vec<Item>,
    /// What shows under the heading when the group lists no model.
    pub empty: &'static str,
}

/// `Group::empty` for a harness with models to list.
pub const NO_MODELS: &str = "No models";
/// `Group::empty` for a harness whose binary isn't there.
pub const NOT_INSTALLED: &str = "Not installed";
/// `Group::empty` for a harness whose models the person picks, with none picked yet.
pub const NONE_PICKED: &str = "None picked in Settings › Harnesses";
/// `Group::empty` for a harness that lists its own models and listed none.
pub const NONE_LISTED: &str = "None listed. See Settings › Harnesses";

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    pub active: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permission {
    pub mode: PermissionMode,
    /// The harness put itself in plan mode, which it leaves on its own.
    pub planning: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextUse {
    pub tokens: u32,
    pub window: u32,
    /// The CLI's own rounded figure, which wins over `meterPercent`.
    pub reported: Option<u32>,
    pub percent_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextDetail {
    pub tokens: String,
    pub share: f32,
    pub used: String,
    pub free: String,
}

impl ContextUse {
    /// `meterPercent`.
    pub fn percent(self) -> u32 {
        self.reported.map_or_else(
            || {
                let (tokens, window) = (u64::from(self.tokens), u64::from(self.window));
                ((tokens * 100 + window / 2) / window).min(100) as u32
            },
            |reported| reported.min(100),
        )
    }

    pub fn detail(self) -> Option<ContextDetail> {
        let (share, used, free) = match self.reported {
            Some(_) => {
                let used = self.percent();
                (
                    used as f32 / 100.,
                    format!("{used}%"),
                    format!("{}%", 100 - used),
                )
            }
            None => {
                let share = (self.tokens as f32 / self.window as f32).clamp(0.0, 1.0);
                (
                    share,
                    format!("{:.1}%", share * 100.),
                    format!("{:.1}%", (1. - share) * 100.),
                )
            }
        };
        (!self.percent_only).then(|| ContextDetail {
            tokens: format!(
                "{} / {}",
                format_tokens(self.tokens),
                format_tokens(self.window)
            ),
            share,
            used,
            free,
        })
    }
}

// WHY: agy measures its percent against a compaction limit it never reports, so its raw window contradicts it.
pub fn context_percent_only(engine_id: &str) -> bool {
    engine_id == "antigravity"
}

/// `SessionControlsSnapshot`.
#[derive(Clone, Debug, PartialEq)]
pub struct Controls {
    /// None for a terminal agent whose engine is no harness.
    pub harness: Option<Harness>,
    /// False once the session has ended, unless its start failed.
    pub interactive: bool,
    pub context: Option<ContextUse>,
    /// None on OpenCode, which has no mode menu.
    pub permission: Option<Permission>,
    /// `permissionChoices`: a terminal agent's relaunch toggle, whose pill is always live.
    pub choices: Option<Vec<PermissionMode>>,
    /// None for a terminal agent that hasn't reported one.
    pub model: Option<Choice>,
    pub groups: Vec<Group>,
    /// None on OpenCode and on a Claude model with no tiers.
    pub effort: Option<(Choice, Vec<Item>)>,
    /// `actions.restart`: a terminal agent's Restart button.
    pub restart: bool,
}

impl Controls {
    pub fn dump(&self) -> Value {
        json!({
            "harness": self.harness.map(Harness::as_str),
            "interactive": self.interactive,
            "context": self.context.map(|c| json!({
                "tokens": c.tokens,
                "window": c.window,
                "percent": c.percent(),
                "detail": c.detail().map(|d| json!({
                    "tokens": d.tokens,
                    "share": (d.share * 100.).round(),
                    "used": d.used,
                    "free": d.free,
                })),
            })),
            "permission": self.permission.map(|p| json!({ "mode": p.mode, "planning": p.planning })),
            "model": self.model.as_ref().map(|m| json!({ "label": m.label, "active": m.active })),
            "effort": self.effort.as_ref().map(|(c, _)| json!({ "label": c.label, "active": c.active })),
            "efforts": self.effort.as_ref().map(|(_, items)| items.iter().map(|i| &i.key).collect::<Vec<_>>()),
        })
    }
}

/// What a menu pick changes.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// A namespaced key: `claude:sonnet`, `codex:<id>`, `opencode:<provider>/<id>`.
    Model(String),
    Effort(String),
    Permission(PermissionMode),
}

/// The status bar's menus, which the composer's `/model`, `/effort` and `/permissions` open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    Context,
    Permission,
    Model,
    Effort,
}

/// `effectiveHarnessKey`.
pub fn default_harness(settings: Option<&AppSettings>) -> Harness {
    match settings.and_then(|s| s.providers.default_harness.as_deref()) {
        Some("opencode" | "ollama") => Harness::Opencode,
        Some("codex") => Harness::Codex,
        _ => Harness::Claude,
    }
}
