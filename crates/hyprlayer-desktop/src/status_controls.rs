//! Pure status-bar session control snapshot and menu types shared between the status bar
//! cluster and terminal-agent controls.

use std::num::NonZeroU32;

use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::{Harness, PermissionMode};
use hyprlayer_models::{PtyAgentContext, SessionContext};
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
pub enum ContextUse {
    Percent(u32),
    Tokens(u32),
    Share {
        tokens: u32,
        window: NonZeroU32,
    },
    Measured {
        tokens: u32,
        window: NonZeroU32,
        percent: u32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextDetail {
    pub tokens: String,
    pub share: f32,
    pub used: String,
    pub free: String,
}

impl ContextUse {
    pub fn share(tokens: u32, window: u32) -> Option<Self> {
        NonZeroU32::new(window).map(|window| Self::Share { tokens, window })
    }

    // WHY: claude compacts at a limit below its model's window, so a share of that window contradicts its own percent.
    pub fn of_chat(harness: Harness, tokens: u32, window: Option<u32>) -> Option<Self> {
        match harness {
            Harness::Claude | Harness::Antigravity => Some(Self::Tokens(tokens)),
            _ => Self::share(tokens, window?),
        }
    }

    // WHY: claude and agy measure their percent against a compaction limit they don't report, so their token pair contradicts it.
    pub fn of_terminal(engine_id: &str, context: &PtyAgentContext) -> Option<Self> {
        match engine_id {
            "claude-code" | "antigravity" => context.percent.map(|p| Self::Percent(p.min(100))),
            _ => Self::share(context.tokens, context.window),
        }
    }

    pub fn of_session(harness: Harness, context: SessionContext) -> Option<Self> {
        let SessionContext {
            tokens,
            window,
            percent,
        } = context;
        percent
            .zip(window.and_then(NonZeroU32::new))
            .map(|(percent, window)| Self::Measured {
                tokens,
                window,
                percent,
            })
            .or_else(|| Self::of_chat(harness, tokens, window))
    }

    /// `meterPercent`.
    pub fn percent(self) -> Option<u32> {
        match self {
            Self::Percent(percent) | Self::Measured { percent, .. } => Some(percent),
            Self::Tokens(_) => None,
            Self::Share { tokens, window } => {
                let (tokens, window) = (u64::from(tokens), u64::from(window.get()));
                Some(((tokens * 100 + window / 2) / window).min(100) as u32)
            }
        }
    }

    pub fn fraction(self) -> Option<f64> {
        match self {
            Self::Share { tokens, window } => Some(f64::from(tokens) / f64::from(window.get())),
            _ => self.percent().map(|percent| f64::from(percent) / 100.),
        }
    }

    pub fn figures(self) -> Option<String> {
        match self {
            Self::Percent(_) => None,
            Self::Tokens(tokens) => Some(format_tokens(tokens)),
            Self::Share { tokens, window } | Self::Measured { tokens, window, .. } => {
                Some(of_window(tokens, window.get()))
            }
        }
    }

    pub fn detail(self) -> Option<ContextDetail> {
        let Self::Share { tokens, window } = self else {
            return None;
        };
        let share = (tokens as f32 / window.get() as f32).min(1.0);
        Some(ContextDetail {
            tokens: of_window(tokens, window.get()),
            share,
            used: format!("{:.1}%", share * 100.),
            free: format!("{:.1}%", (1. - share) * 100.),
        })
    }
}

pub fn of_window(tokens: u32, window: u32) -> String {
    format!("{} / {}", format_tokens(tokens), format_tokens(window))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatAgentBadge {
    pub key: String,
    pub name: String,
    pub exists: Option<bool>,
}

/// `SessionControlsSnapshot`.
#[derive(Clone, Debug, PartialEq)]
pub struct Controls {
    /// None for a terminal agent whose engine is no harness.
    pub harness: Option<Harness>,
    /// False once the session has ended, unless its start failed.
    pub interactive: bool,
    pub context: Option<ContextUse>,
    pub agent: Option<ChatAgentBadge>,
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
        let mut dump = json!({
            "harness": self.harness.map(Harness::as_str),
            "interactive": self.interactive,
            "context": self.context.map(|c| match c {
                ContextUse::Tokens(tokens) => json!({ "tokens": tokens }),
                ContextUse::Measured { .. } => json!({
                    "percent": c.percent(),
                    "figures": c.figures(),
                }),
                ContextUse::Percent(_) | ContextUse::Share { .. } => json!({
                    "percent": c.percent(),
                    "detail": c.detail().map(|d| json!({
                        "tokens": d.tokens,
                        "share": (f64::from(d.share) * 1000.).round() / 10.,
                        "used": d.used,
                        "free": d.free,
                    })),
                }),
            }),
            "permission": self.permission.map(|p| json!({ "mode": p.mode, "planning": p.planning })),
            "model": self.model.as_ref().map(|m| json!({ "label": m.label, "active": m.active })),
            "effort": self.effort.as_ref().map(|(c, _)| json!({ "label": c.label, "active": c.active })),
            "efforts": self.effort.as_ref().map(|(_, items)| items.iter().map(|i| &i.key).collect::<Vec<_>>()),
        });
        if let (Some(agent), Some(fields)) = (self.agent.as_ref(), dump.as_object_mut()) {
            fields.insert(
                "agent".into(),
                json!({
                    "key": agent.key,
                    "name": agent.name,
                    "exists": agent.exists,
                }),
            );
        }
        dump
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
        Some("antigravity") => Harness::Antigravity,
        _ => Harness::Claude,
    }
}
