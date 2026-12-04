//! The focused chat tab's session controls (`usePublishSessionControls` in `SessionChat.tsx`):
//! the tab's picks over its session's row and Settings, resolved against the catalogs, and what
//! each pick does to the session.

use std::collections::{HashMap, HashSet};

use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::codex::CodexModel;
use hyprlayer_core::models::Session as Row;
use hyprlayer_core::opencode::catalog::CatalogProvider;
use hyprlayer_core::opencode::support::opencode_model_is_supported;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::{Harness, PermissionMode, SessionState, Stage};
use hyprlayer_ui::brand::Brand;
use serde_json::{json, Value};

use crate::catalog::{
    claude_model_key, codex_efforts, effective_effort, efforts_for, model_display_name,
    model_option, resolve_codex_effort, resume_flag, supports_ultracode, visible_models,
    ModelOption, Tier, ULTRACODE,
};
use crate::features::goals::{permission_label, stage_permission, Launch, PERMISSIONS};
use crate::features::session::store::{is_busy, SessionEntry};

const LOCKED: &str =
    "Locked to this session's provider. Start a new agent to use a different provider";

pub use crate::tabs::tree::Picks;

/// What the tab knows of its session: its row while listed and its entry once read.
#[derive(Clone, Copy)]
pub struct Facts<'a> {
    pub lead_harness: Option<Harness>,
    /// The tab holds a session.
    pub started: bool,
    pub row: Option<&'a Row>,
    pub entry: Option<&'a SessionEntry>,
    /// The stage an unstarted tab launches in.
    pub stage: Stage,
}

/// The reads the controls resolve against.
#[derive(Clone, Copy)]
pub struct Sources<'a> {
    pub settings: Option<&'a AppSettings>,
    pub claude: &'a [ModelOption],
    pub codex: &'a [CodexModel],
    pub opencode: &'a [CatalogProvider],
}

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
    fn new(key: impl Into<String>, label: impl Into<String>) -> Self {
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

    fn tier(t: Tier) -> Self {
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
}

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
}

impl ContextUse {
    /// `meterPercent`.
    pub fn percent(self) -> u32 {
        self.reported.unwrap_or_else(|| {
            (100 * u64::from(self.tokens) / u64::from(self.window)).min(100) as u32
        })
    }

    pub fn used(self) -> f32 {
        (self.tokens as f32 / self.window as f32).clamp(0.0, 1.0)
    }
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
            "context": self.context.map(|c| json!({ "tokens": c.tokens, "window": c.window })),
            "permission": self.permission.map(|p| json!({ "mode": p.mode, "planning": p.planning })),
            "model": self.model.as_ref().map(|m| json!({ "label": m.label, "active": m.active })),
            "effort": self.effort.as_ref().map(|(c, _)| json!({ "label": c.label, "active": c.active })),
            "efforts": self.effort.as_ref().map(|(_, items)| items.iter().map(|i| &i.key).collect::<Vec<_>>()),
        })
    }
}

/// The controls, what a start launches with, and what the picks act on.
pub struct Resolved {
    pub controls: Controls,
    pub launch: Launch,
    model: ModelOption,
    catalog: Vec<ModelOption>,
    claude_effort: Option<String>,
    requested: Option<PermissionMode>,
    locked: Option<String>,
    row_takes_claude: bool,
}

/// `PERMISSION_MODES[].short`.
pub fn permission_short(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "Ask",
        PermissionMode::AcceptEdits => "Edits",
        PermissionMode::Plan => "Plan",
        PermissionMode::Auto => "Auto",
        PermissionMode::DontAsk => "No ask",
        PermissionMode::BypassPermissions => "Bypass",
    }
}

pub fn permission_items() -> Vec<(PermissionMode, Item)> {
    PERMISSIONS
        .iter()
        .map(|&m| {
            let item = Item::new(m.as_str(), permission_label(m));
            let danger = m == PermissionMode::BypassPermissions;
            (m, Item { danger, ..item })
        })
        .collect()
}

/// `effectiveHarnessKey`.
fn default_harness(settings: Option<&AppSettings>) -> Harness {
    match settings.and_then(|s| s.providers.default_harness.as_deref()) {
        Some("opencode" | "ollama") => Harness::Opencode,
        Some("codex") => Harness::Codex,
        _ => Harness::Claude,
    }
}

/// `modelProvider`.
fn provider(harness: Harness, opencode_model: Option<&str>) -> Option<String> {
    match harness {
        Harness::Opencode => opencode_model
            .and_then(|m| m.split('/').next())
            .filter(|p| !p.is_empty())
            .map(str::to_string),
        Harness::Codex => Some("codex".into()),
        Harness::Claude => Some("claude".into()),
    }
}

fn session_ended(entry: &SessionEntry) -> bool {
    is_terminal(entry.view.state) || entry.sync.as_ref().is_some_and(|s| s.gone)
}

fn live(entry: &SessionEntry) -> bool {
    entry.live && !is_terminal(entry.view.state)
}

pub fn resolve(picks: &Picks, facts: Facts, sources: Sources) -> Resolved {
    let settings = sources.settings;
    let providers = settings.map(|s| &s.providers);
    let started = facts.started;
    let failed_start = facts
        .entry
        .is_some_and(|e| e.view.state == SessionState::SpawnFailed);
    let never_launched = failed_start && facts.row.is_some_and(|r| r.provider_session_id.is_none());
    let row_harness = (facts.row.map(|r| r.harness)).or(facts.entry.and_then(|e| e.harness));
    let row_for = |h: Harness| facts.row.filter(|r| r.harness == h);

    let catalog = sources.claude.to_vec();
    let model_key = (picks.model.clone())
        .or_else(|| {
            row_for(Harness::Claude)
                .and_then(|r| r.model.as_deref())
                .map(|m| claude_model_key(m, &catalog))
        })
        .or_else(|| providers.and_then(|p| p.claude.default_model.clone()))
        .unwrap_or_default();
    let model = model_option(&model_key, &catalog);
    let claude_effort = (picks.effort.clone())
        .or_else(|| row_for(Harness::Claude).and_then(|r| r.effort.clone()))
        .or_else(|| providers.and_then(|p| p.claude.default_effort.clone()));
    let effort = effective_effort(claude_effort.as_deref(), &model);
    let plan_default = providers.is_some_and(|p| p.claude.default_plan_mode);
    let requested = picks.permission.or(match (started, facts.entry) {
        (true, entry) => entry
            .and_then(|e| e.permission_mode)
            .or_else(|| facts.row.and_then(|r| r.requested_permission_mode)),
        (false, _) => plan_default.then_some(PermissionMode::Plan),
    });
    let mode = requested
        .or_else(|| facts.row.and_then(|r| r.permission_mode))
        .unwrap_or_else(|| stage_permission(facts.row.map_or(facts.stage, |r| r.stage)));

    let harness = match never_launched {
        true => picks.harness.or(row_harness),
        false => row_harness.or(picks.harness),
    }
    .or(facts.lead_harness)
    .unwrap_or_else(|| default_harness(settings));

    let oc_selected: &[String] = providers.map_or(&[], |p| &p.opencode.selected_models);
    let ollama: Vec<String> = providers
        .map_or(&[][..], |p| &p.ollama.selected_models)
        .iter()
        .map(|id| format!("ollama/{id}"))
        .collect();
    let names: HashMap<String, (&str, &str)> = sources
        .opencode
        .iter()
        .flat_map(|p| {
            p.models.iter().map(move |m| {
                (
                    format!("{}/{}", p.id, m.id),
                    (m.name.as_str(), p.name.as_str()),
                )
            })
        })
        .collect();
    let known: Option<HashSet<&String>> = sources
        .opencode
        .iter()
        .any(|p| p.available.is_some())
        .then(|| names.keys().collect());
    let usable = |id: Option<String>| id.filter(|id| known.as_ref().is_none_or(|k| k.contains(id)));
    let oc_models: Vec<String> = oc_selected
        .iter()
        .filter(|id| known.as_ref().is_none_or(|k| k.contains(id)))
        .cloned()
        .collect();
    let oc_row_model = picks
        .opencode_model
        .is_none()
        .then(|| row_for(Harness::Opencode).and_then(|r| r.model.clone()))
        .flatten();
    let oc_model = oc_row_model.or_else(|| {
        [
            usable(picks.opencode_model.clone()),
            usable(providers.and_then(|p| p.opencode.default_model.clone())),
            providers.and_then(|p| p.ollama.default_model.clone()),
        ]
        .into_iter()
        .flatten()
        .chain(oc_models.iter().cloned())
        .chain(ollama.iter().cloned())
        .find(|m| opencode_model_is_supported(m))
    });
    let oc_label = |id: &str| {
        names
            .get(id)
            .map(|(model, _)| model.to_string())
            .unwrap_or_else(|| id.rsplit('/').next().unwrap_or(id).to_string())
    };

    let codex_selected: &[String] = providers.map_or(&[], |p| &p.codex.selected_models);
    let codex_models: Vec<String> = if codex_selected.is_empty() {
        sources.codex.iter().map(|m| m.id.clone()).collect()
    } else {
        codex_selected.to_vec()
    };
    let codex_model = (picks.codex_model.clone())
        .or_else(|| row_for(Harness::Codex).and_then(|r| r.model.clone()))
        .or_else(|| providers.and_then(|p| p.codex.default_model.clone()))
        .or_else(|| codex_models.first().cloned());
    let codex_supported: &[String] = sources
        .codex
        .iter()
        .find(|m| Some(&m.id) == codex_model.as_ref())
        .map_or(&[], |m| &m.supported_efforts);
    let codex_effort = resolve_codex_effort(
        (picks.codex_effort.as_deref())
            .or_else(|| row_for(Harness::Codex).and_then(|r| r.effort.as_deref()))
            .or_else(|| providers.and_then(|p| p.codex.default_effort.as_deref())),
        codex_supported,
    );

    let locked = (started && !never_launched)
        .then(|| provider(harness, oc_model.as_deref()))
        .flatten();
    let lock = |item: Item, of: Option<String>| Item {
        disabled: (locked.is_some() && of != locked).then(|| LOCKED.into()),
        ..item
    };
    let claude_row = |m: &ModelOption| {
        let row = Item {
            hint: match m.disabled {
                true => Some(
                    m.description
                        .clone()
                        .unwrap_or_else(|| "unavailable".into()),
                ),
                false => m.hint.clone(),
            },
            brand: Some(Brand::Claude),
            ..Item::new(format!("claude:{}", m.key), m.label.clone())
        };
        match m.disabled {
            true => Item {
                disabled: Some(
                    (m.description.clone())
                        .unwrap_or_else(|| "Unavailable in this CLI version".into()),
                ),
                ..row
            },
            false => lock(row, Some("claude".into())),
        }
    };
    let visible = visible_models(
        providers.and_then(|p| p.claude.visible_models.as_deref()),
        &catalog,
    );
    let (unlisted, listed): (Vec<&ModelOption>, Vec<&ModelOption>) =
        visible.iter().partition(|m| m.unlisted);
    let opencode_row = |id: &String, label: String, hint: Option<String>, brand: Brand| {
        let row = Item {
            hint,
            brand: Some(brand),
            ..Item::new(format!("opencode:{id}"), label)
        };
        lock(row, provider(Harness::Opencode, Some(id)))
    };
    let groups: Vec<Group> = [
        Some(Group {
            key: "claude",
            label: "Claude Code",
            brand: Brand::Claude,
            items: listed.into_iter().map(claude_row).collect(),
            more: unlisted.into_iter().map(claude_row).collect(),
        }),
        Some(Group {
            key: "codex",
            label: "Codex",
            brand: Brand::OpenAi,
            items: (codex_models.iter())
                .map(|id| {
                    let row = Item {
                        brand: Some(Brand::OpenAi),
                        ..Item::new(format!("codex:{id}"), id.clone())
                    };
                    lock(row, Some("codex".into()))
                })
                .collect(),
            more: Vec::new(),
        }),
        Some(Group {
            key: "opencode",
            label: "OpenCode",
            brand: Brand::OpenCode,
            items: (oc_models.iter())
                .map(|id| {
                    let hint = names.get(id).map(|(_, p)| p.to_string());
                    opencode_row(id, oc_label(id), hint, Brand::OpenCode)
                })
                .collect(),
            more: Vec::new(),
        }),
        (!ollama.is_empty()).then(|| Group {
            key: "ollama",
            label: "Ollama (local)",
            brand: Brand::Ollama,
            items: (ollama.iter())
                .map(|id| {
                    let label = id.trim_start_matches("ollama/").to_string();
                    opencode_row(id, label, Some("Ollama".into()), Brand::Ollama)
                })
                .collect(),
            more: Vec::new(),
        }),
    ]
    .into_iter()
    .flatten()
    .collect();

    let model_choice = match harness {
        Harness::Opencode => Choice {
            label: oc_model
                .as_deref()
                .map_or_else(|| "Select a model".into(), oc_label),
            active: oc_model
                .as_ref()
                .map_or_else(String::new, |m| format!("opencode:{m}")),
        },
        Harness::Codex => Choice {
            label: codex_model
                .clone()
                .unwrap_or_else(|| "Select a model".into()),
            active: codex_model
                .as_ref()
                .map_or_else(String::new, |m| format!("codex:{m}")),
        },
        // The live catalog labels its default model "Default"; name the model it resolves to.
        Harness::Claude => Choice {
            label: (model.resolved_model.as_deref())
                .and_then(model_display_name)
                .unwrap_or_else(|| model.label.clone()),
            active: format!("claude:{}", model.key),
        },
    };
    let claude_tiers = efforts_for(&model);
    let effort_control = match harness {
        Harness::Codex => Some((
            Choice {
                label: codex_effort.label.clone(),
                active: codex_effort.key.clone(),
            },
            codex_efforts(codex_supported)
                .into_iter()
                .map(Item::tier)
                .collect(),
        )),
        Harness::Claude if !claude_tiers.is_empty() => Some((
            Choice {
                label: effort
                    .as_ref()
                    .map_or_else(|| "Default".into(), |e| e.label.clone()),
                active: effort.as_ref().map_or_else(String::new, |e| e.key.clone()),
            },
            claude_tiers
                .into_iter()
                .map(|t| {
                    let blocked = t.key == ULTRACODE && !supports_ultracode(&model);
                    let accent = t.key == ULTRACODE;
                    Item {
                        hint: blocked.then(|| "needs an xhigh-capable model".into()),
                        disabled: blocked.then(|| "needs an xhigh-capable model".into()),
                        accent,
                        ..Item::tier(t)
                    }
                })
                .collect(),
        )),
        _ => None,
    };

    let entry = facts.entry;
    let controls = Controls {
        harness: Some(harness),
        interactive: !entry.is_some_and(session_ended) || failed_start,
        context: entry.and_then(|e| {
            let window = e.view.context_window.filter(|w| *w > 0)?;
            Some(ContextUse {
                tokens: e.view.context_tokens?,
                window,
                reported: None,
            })
        }),
        permission: (harness != Harness::Opencode).then_some(Permission {
            mode,
            planning: entry.is_some_and(|e| e.live && e.planning),
        }),
        choices: None,
        model: Some(model_choice),
        groups,
        effort: effort_control,
        restart: false,
    };
    let launch = Launch {
        harness,
        model: match harness {
            Harness::Opencode => oc_model,
            Harness::Codex => codex_model,
            Harness::Claude => model.flag.clone(),
        },
        effort: match harness {
            Harness::Codex => Some(codex_effort.key),
            Harness::Opencode => None,
            Harness::Claude => effort.map(|e| e.key),
        },
        permission: requested,
    };
    Resolved {
        controls,
        launch,
        model,
        catalog,
        claude_effort,
        requested,
        locked,
        row_takes_claude: !never_launched || row_harness == Some(Harness::Claude),
    }
}

/// A status-bar pick.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// A namespaced key: `claude:sonnet`, `codex:<id>`, `opencode:<provider>/<id>`.
    Model(String),
    Effort(String),
    Permission(PermissionMode),
}

/// The app's own confirm, before a pick that interrupts a running turn.
#[derive(Clone, Debug, PartialEq)]
pub struct Confirm {
    pub title: &'static str,
    pub message: String,
    pub action: &'static str,
}

/// What a pick does to a started session.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Permission {
        mode: PermissionMode,
        in_place: bool,
    },
    /// Claude reads its model at launch: a live one relaunches on it.
    ClaudeModel {
        flag: String,
        effort: Option<String>,
        mode: Option<PermissionMode>,
    },
    /// The row takes it, and the live driver with it.
    Model(String),
    Effort(Option<String>),
}

/// A pick's confirm, if it needs one, then the tab's new picks and the session's change.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub confirm: Option<Confirm>,
    pub picks: Picks,
    pub op: Option<Op>,
}

impl Resolved {
    /// `onPickModel`, `handlePermissionModeChange` and the effort handlers; `None` changes nothing.
    pub fn plan(&self, picks: &Picks, facts: Facts, pick: Pick) -> Option<Plan> {
        let started = facts.started;
        let live = facts.entry.is_some_and(live);
        let busy = live && facts.entry.is_some_and(|e| is_busy(&e.view));
        let harness = self.controls.harness.unwrap_or_default();
        match pick {
            Pick::Permission(mode) => {
                let in_place = harness == Harness::Claude;
                let changes = facts.entry.and_then(|e| e.permission_mode) != Some(mode);
                Some(Plan {
                    confirm: (busy && !in_place && changes).then(|| Confirm {
                        title: "Restart session?",
                        message: format!(
                            "Restart this session to apply “{}”? The active turn will be interrupted.",
                            permission_label(mode)
                        ),
                        action: "Restart",
                    }),
                    picks: Picks {
                        permission: Some(mode),
                        ..picks.clone()
                    },
                    // A session that isn't live takes the mode to its next launch.
                    op: started.then_some(Op::Permission { mode, in_place }),
                })
            }
            Pick::Effort(key) => match harness {
                Harness::Codex => Some(Plan {
                    confirm: None,
                    picks: Picks {
                        codex_effort: Some(key.clone()),
                        ..picks.clone()
                    },
                    op: started.then_some(Op::Effort(Some(key))),
                }),
                _ => {
                    let clamped = effective_effort(Some(&key), &self.model).map(|e| e.key);
                    Some(Plan {
                        confirm: None,
                        picks: Picks {
                            effort: Some(key),
                            ..picks.clone()
                        },
                        op: (started && self.row_takes_claude).then_some(Op::Effort(clamped)),
                    })
                }
            },
            Pick::Model(namespaced) => {
                let (picked, id) = namespaced.split_once(':')?;
                let picked = Harness::parse(picked);
                if self.locked.is_some() && provider(picked, Some(id)) != self.locked {
                    return None;
                }
                let picks = Picks {
                    harness: Some(picked),
                    ..picks.clone()
                };
                match picked {
                    Harness::Opencode | Harness::Codex => Some(Plan {
                        confirm: None,
                        picks: match picked {
                            Harness::Codex => Picks {
                                codex_model: Some(id.into()),
                                ..picks
                            },
                            _ => Picks {
                                opencode_model: Some(id.into()),
                                ..picks
                            },
                        },
                        op: started.then(|| Op::Model(id.into())),
                    }),
                    Harness::Claude => Some(self.claude_model(picks, id, started, busy)),
                }
            }
        }
    }

    /// `applyClaudeModel`.
    fn claude_model(&self, picks: Picks, key: &str, started: bool, busy: bool) -> Plan {
        let next = model_option(key, &self.catalog);
        if key == self.model.key || next.disabled {
            return Plan {
                confirm: None,
                picks,
                op: None,
            };
        }
        let effort = effective_effort(self.claude_effort.as_deref(), &next).map(|e| e.key);
        Plan {
            confirm: busy.then(|| Confirm {
                title: "Switch model?",
                message: format!(
                    "Restart this session to switch to {}? The active turn will be interrupted.",
                    next.label
                ),
                action: "Switch model",
            }),
            op: (started && self.row_takes_claude).then(|| Op::ClaudeModel {
                flag: resume_flag(&next),
                effort,
                mode: self.requested,
            }),
            picks: Picks {
                model: Some(key.into()),
                ..picks
            },
        }
    }
}
