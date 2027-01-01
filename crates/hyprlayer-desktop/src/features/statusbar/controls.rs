//! The focused chat tab's session controls (`usePublishSessionControls` in `SessionChat.tsx`):
//! the tab's picks over its session's row and Settings, resolved against the catalogs, and what
//! each pick does to the session.

use std::collections::{HashMap, HashSet};

use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_core::antigravity::{AgyPosture, AntigravityModel};
use hyprlayer_core::codex::CodexModel;
use hyprlayer_core::models::Session as Row;
use hyprlayer_core::opencode::catalog::CatalogProvider;
use hyprlayer_core::opencode::support::opencode_model_is_supported;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use hyprlayer_core::settings::{AppSettings, LeadSettings};
use hyprlayer_core::{Harness, PermissionMode, SessionState, Stage};
use hyprlayer_ui::brand::Brand;

use crate::catalog::{
    ModelOption, ULTRACODE, antigravity_efforts, claude_model_key, codex_efforts, effective_effort,
    efforts_for, model_option, resolve_antigravity_effort, resolve_codex_effort, resume_flag,
    shown_model_name, supports_ultracode, visible_models,
};
use crate::features::goals::{Launch, PERMISSIONS, permission_label, stage_permission};
use crate::features::session::composer::{AgentOverrides, ResolvedChatAgent};
use crate::features::session::store::{SessionEntry, is_busy};

const LOCKED: &str =
    "Locked to this session's provider. Start a new agent to use a different provider";

const LEAD_LOCKED: &str = "The Lead's engine is set in Settings → Lead Engineer";

pub use crate::status_controls::{
    ChatAgentBadge, Choice, ContextUse, Controls, Group, Item, Permission, Pick,
};
use crate::status_controls::{NO_MODELS, NONE_LISTED, NONE_PICKED, NOT_INSTALLED, default_harness};
pub use crate::tabs::tree::Picks;

/// What the tab knows of its session: its row while listed and its entry once read.
#[derive(Clone, Copy)]
pub struct Facts<'a> {
    pub lead_harness: Option<Harness>,
    pub starts_lead: bool,
    /// The tab holds a session.
    pub started: bool,
    pub row: Option<&'a Row>,
    pub entry: Option<&'a SessionEntry>,
    /// The stage an unstarted tab launches in.
    pub stage: Stage,
    pub agent: Option<&'a ResolvedChatAgent>,
}

/// The reads the controls resolve against.
#[derive(Clone, Copy)]
pub struct Sources<'a> {
    pub settings: Option<&'a AppSettings>,
    pub claude: &'a [ModelOption],
    pub claude_answered: bool,
    pub codex: &'a [CodexModel],
    pub antigravity: &'a [AntigravityModel],
    pub opencode: &'a [CatalogProvider],
    /// The bootstrap's binaries; empty before it is read.
    pub binaries: &'a [BinaryStatus],
    pub antigravity_supported: bool,
    pub antigravity_lead_supported: bool,
}

/// What an empty group says: its binary is missing, or it is there and reports no models. An
/// unread bootstrap says nothing about the binary, so it reads as there.
fn empty_note(kind: BinaryKind, binaries: &[BinaryStatus]) -> &'static str {
    match binaries.iter().find(|b| b.kind == kind) {
        Some(b) if b.state != BinaryState::Ok => NOT_INSTALLED,
        _ => NO_MODELS,
    }
}

/// The controls, what a start launches with, and what the picks act on.
pub struct Resolved {
    pub controls: Controls,
    pub launch: Launch,
    pub agent_overrides: AgentOverrides,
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

/// `modelProvider`.
fn provider(harness: Harness, opencode_model: Option<&str>) -> Option<String> {
    match harness {
        Harness::Opencode => opencode_model
            .and_then(|m| m.split('/').next())
            .filter(|p| !p.is_empty())
            .map(str::to_string),
        Harness::Codex => Some("codex".into()),
        Harness::Antigravity => Some("antigravity".into()),
        Harness::Claude => Some("claude".into()),
    }
}

fn session_ended(entry: &SessionEntry) -> bool {
    is_terminal(entry.view.state) || entry.sync.as_ref().is_some_and(|s| s.gone)
}

fn live(entry: &SessionEntry) -> bool {
    entry.live && !is_terminal(entry.view.state)
}

fn next_permission(
    picks: &Picks,
    harness: Harness,
    settings: Option<&AppSettings>,
    agent: Option<&ResolvedChatAgent>,
) -> Option<PermissionMode> {
    let plans_by_default = settings.is_some_and(|s| s.providers.claude.default_plan_mode);
    picks
        .permission
        .or_else(|| {
            picks
                .chat_permission
                .filter(|_| harness != Harness::Opencode)
        })
        .or_else(|| {
            agent
                .and_then(|a| a.permission_mode)
                .filter(|_| harness != Harness::Opencode)
        })
        .or_else(|| plans_by_default.then_some(PermissionMode::Plan))
}

pub fn resolve(picks: &Picks, facts: Facts, sources: Sources) -> Resolved {
    let settings = sources.settings;
    let providers = settings.map(|s| &s.providers);
    let started = facts.started;
    let agent = (!started).then_some(facts.agent).flatten();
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
        .or_else(|| {
            agent
                .and_then(|a| a.claude_model.as_deref())
                .map(|m| claude_model_key(m, &catalog))
        })
        .or_else(|| providers.and_then(|p| p.claude.default_model.clone()))
        .unwrap_or_default();
    let model = model_option(&model_key, &catalog);
    let claude_effort = (picks.effort.clone())
        .or_else(|| row_for(Harness::Claude).and_then(|r| r.effort.clone()))
        .or_else(|| agent.and_then(|a| a.effort.clone()))
        .or_else(|| providers.and_then(|p| p.claude.default_effort.clone()));
    let effort = effective_effort(claude_effort.as_deref(), &model);
    let harness = match never_launched {
        true => picks.harness.or(row_harness),
        false => row_harness.or(picks.harness),
    }
    .or_else(|| agent.and_then(|a| a.harness))
    .or(facts.lead_harness)
    .unwrap_or_else(|| default_harness(settings));
    let agy_allowed = if facts.starts_lead {
        sources.antigravity_lead_supported
    } else {
        sources.antigravity_supported
    };
    let harness = if !agy_allowed && !started && harness == Harness::Antigravity {
        Harness::Claude
    } else {
        harness
    };

    let requested = match (started, facts.entry) {
        (true, entry) => entry
            .and_then(|e| e.permission_mode)
            .or_else(|| facts.row.and_then(|r| r.requested_permission_mode))
            .or(picks.permission),
        (false, _) => next_permission(picks, harness, settings, agent),
    };
    let mode = requested
        .or_else(|| facts.row.and_then(|r| r.permission_mode))
        .unwrap_or_else(|| stage_permission(facts.row.map_or(facts.stage, |r| r.stage)));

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
    let oc_models: Vec<String> = oc_selected
        .iter()
        .filter(|id| known.as_ref().is_none_or(|k| k.contains(id)))
        .cloned()
        .collect();
    let usable = |id: &String| match id.starts_with("ollama/") {
        true => providers.is_none() || ollama.contains(id) || oc_models.contains(id),
        false => known.as_ref().is_none_or(|k| k.contains(id)),
    };
    let oc_row_model = picks
        .opencode_model
        .is_none()
        .then(|| row_for(Harness::Opencode).and_then(|r| r.model.clone()))
        .flatten();
    let oc_model = oc_row_model.or_else(|| {
        [
            (picks.opencode_model.clone()).filter(|id| started || usable(id)),
            agent
                .and_then(|a| a.harness_models.get("opencode").cloned())
                .filter(usable),
            (providers.and_then(|p| p.opencode.default_model.clone())).filter(usable),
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
        .or_else(|| agent.and_then(|a| a.harness_models.get("codex").cloned()))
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
            .or_else(|| agent.and_then(|a| a.effort.as_deref()))
            .or_else(|| providers.and_then(|p| p.codex.default_effort.as_deref())),
        codex_supported,
    );

    let antigravity_selected: &[String] = providers.map_or(&[], |p| &p.antigravity.selected_models);
    let antigravity_models: Vec<String> = if antigravity_selected.is_empty() {
        sources.antigravity.iter().map(|m| m.id.clone()).collect()
    } else {
        antigravity_selected.to_vec()
    };
    let antigravity_model = picks
        .antigravity_model
        .clone()
        .or_else(|| row_for(Harness::Antigravity).and_then(|r| r.model.clone()))
        .or_else(|| agent.and_then(|a| a.harness_models.get("antigravity").cloned()))
        .or_else(|| {
            providers
                .and_then(|p| p.antigravity.default_model.clone())
                .filter(|m| !m.is_empty())
        })
        .or_else(|| antigravity_models.first().cloned());
    let antigravity_label = |id: &str| {
        sources
            .antigravity
            .iter()
            .find(|m| m.id == id)
            .map_or_else(|| id.to_string(), |m| m.display_name.clone())
    };
    let antigravity_supported_efforts: &[String] = sources
        .antigravity
        .iter()
        .find(|m| Some(&m.id) == antigravity_model.as_ref())
        .map_or(&[], |m| &m.supported_efforts);
    let antigravity_effort = resolve_antigravity_effort(
        picks
            .antigravity_effort
            .as_deref()
            .or_else(|| row_for(Harness::Antigravity).and_then(|r| r.effort.as_deref()))
            .or_else(|| agent.and_then(|a| a.effort.as_deref()))
            .or_else(|| providers.and_then(|p| p.antigravity.default_effort.as_deref())),
        antigravity_supported_efforts,
    );

    let locked = ((started && !never_launched) || facts.starts_lead)
        .then(|| provider(harness, oc_model.as_deref()))
        .flatten();
    let lock = |item: Item, of: Option<String>| Item {
        disabled: (locked.is_some() && of != locked).then(|| match facts.starts_lead {
            true => LEAD_LOCKED.into(),
            false => LOCKED.into(),
        }),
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
            empty: empty_note(BinaryKind::Claude, sources.binaries),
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
            empty: match empty_note(BinaryKind::Codex, sources.binaries) {
                NO_MODELS if codex_selected.is_empty() => NONE_LISTED,
                note => note,
            },
        }),
        sources.antigravity_supported.then(|| Group {
            key: "antigravity",
            label: "Antigravity",
            brand: Brand::Antigravity,
            items: (antigravity_models.iter())
                .map(|id| {
                    let row = Item {
                        brand: Some(Brand::Antigravity),
                        ..Item::new(format!("antigravity:{id}"), antigravity_label(id))
                    };
                    lock(row, Some("antigravity".into()))
                })
                .collect(),
            more: Vec::new(),
            empty: match empty_note(BinaryKind::Antigravity, sources.binaries) {
                NO_MODELS if antigravity_selected.is_empty() => NONE_LISTED,
                note => note,
            },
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
            empty: match empty_note(BinaryKind::OpenCode, sources.binaries) {
                NO_MODELS if oc_selected.is_empty() => NONE_PICKED,
                note => note,
            },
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
            empty: NO_MODELS,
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
        Harness::Antigravity => Choice {
            label: antigravity_model
                .as_deref()
                .map_or_else(|| "Select a model".into(), antigravity_label),
            active: antigravity_model
                .as_ref()
                .map_or_else(String::new, |m| format!("antigravity:{m}")),
        },
        // The live catalog labels its default model "Default"; name the model it resolves to.
        Harness::Claude => Choice {
            label: shown_model_name(&model, sources.claude_answered),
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
        Harness::Antigravity if !antigravity_supported_efforts.is_empty() => Some((
            Choice {
                label: antigravity_effort
                    .as_ref()
                    .map_or_else(|| "Default".into(), |e| e.label.clone()),
                active: antigravity_effort
                    .as_ref()
                    .map_or_else(String::new, |e| e.key.clone()),
            },
            antigravity_efforts(antigravity_supported_efforts)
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
    let agent_badge = started.then_some(facts.row).flatten().and_then(|row| {
        let key = row.agent_key.as_ref()?;
        Some(ChatAgentBadge {
            key: key.clone(),
            name: row.agent_name.clone().unwrap_or_else(|| key.clone()),
            exists: row.agent_exists,
        })
    });
    let controls = Controls {
        harness: Some(harness),
        interactive: !entry.is_some_and(session_ended) || failed_start,
        context: entry.and_then(SessionEntry::context_use),
        agent: agent_badge,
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
    let agent_overrides = AgentOverrides {
        harness: picks.harness,
        model: match harness {
            Harness::Opencode => picks.opencode_model.clone(),
            Harness::Codex => picks.codex_model.clone(),
            Harness::Antigravity => picks.antigravity_model.clone(),
            Harness::Claude => picks.model.as_deref().map(|k| {
                model_option(k, &catalog)
                    .flag
                    .unwrap_or_else(|| "default".into())
            }),
        },
        effort: match harness {
            Harness::Codex => picks
                .codex_effort
                .as_deref()
                .map(|e| resolve_codex_effort(Some(e), codex_supported).key),
            Harness::Antigravity => picks.antigravity_effort.as_deref().and_then(|e| {
                resolve_antigravity_effort(Some(e), antigravity_supported_efforts).map(|t| t.key)
            }),
            Harness::Opencode => None,
            Harness::Claude => picks
                .effort
                .as_deref()
                .and_then(|e| effective_effort(Some(e), &model).map(|t| t.key)),
        },
        permission: picks.permission.or_else(|| {
            picks
                .chat_permission
                .filter(|_| harness != Harness::Opencode)
        }),
    };
    let launch = Launch {
        harness,
        model: match harness {
            Harness::Opencode => oc_model,
            Harness::Codex => codex_model,
            Harness::Antigravity => antigravity_model,
            Harness::Claude => model.flag.clone(),
        },
        effort: match harness {
            Harness::Codex => Some(codex_effort.key),
            Harness::Antigravity => antigravity_effort.map(|e| e.key),
            Harness::Opencode => None,
            Harness::Claude => effort.map(|e| e.key),
        },
        permission: requested,
    };
    Resolved {
        controls,
        launch,
        agent_overrides,
        model,
        catalog,
        claude_effort,
        requested,
        locked,
        row_takes_claude: !never_launched || row_harness == Some(Harness::Claude),
    }
}

pub fn lead_picks(picks: &Picks, lead: &LeadSettings, project: &str, sources: Sources) -> Picks {
    let providers = (sources.settings).map_or_else(Default::default, |s| s.providers.clone());
    let harness = match lead.harness(project) {
        Harness::Antigravity if !sources.antigravity_lead_supported => Harness::Claude,
        h => h,
    };
    let chosen = lead.launch_model(harness, &providers);
    let key = |model: Option<String>| match harness {
        Harness::Claude => model.map(|m| claude_model_key(&m, sources.claude)),
        Harness::Codex | Harness::Antigravity | Harness::Opencode => model,
    };
    let (picked_model, picked_effort) = match harness {
        Harness::Claude => (&picks.model, &picks.effort),
        Harness::Codex => (&picks.codex_model, &picks.codex_effort),
        Harness::Antigravity => (&picks.antigravity_model, &picks.antigravity_effort),
        Harness::Opencode => (&picks.opencode_model, &None),
    };
    let model = picked_model.clone().or_else(|| key(chosen.model));
    let effort = picked_effort.clone().or(chosen.effort);
    let permission = (picks.permission)
        .or(picks.chat_permission)
        .or(Some(lead.permission_mode()));
    let own = Picks {
        harness: Some(harness),
        permission,
        ..picks.clone()
    };
    match harness {
        Harness::Claude => Picks {
            model,
            effort,
            ..own
        },
        Harness::Codex => Picks {
            codex_model: model,
            codex_effort: effort,
            ..own
        },
        Harness::Antigravity => Picks {
            antigravity_model: model,
            antigravity_effort: effort,
            ..own
        },
        Harness::Opencode => Picks {
            opencode_model: model,
            ..own
        },
    }
}

pub fn carried_picks(picks: &Picks, facts: Facts, sources: Sources) -> Picks {
    let resolved = resolve(picks, facts, sources);
    let harness = resolved.controls.harness.unwrap_or_default();
    let row = facts.row.filter(|r| r.harness == harness);
    let plan = Some(PermissionMode::Plan);
    let shown = resolved.controls.permission;
    let shows_plan = shown.is_some_and(|p| p.planning || resolved.requested == plan);
    let bypass = PermissionMode::BypassPermissions;
    let shows_bypass = shown.is_some_and(|p| p.mode == bypass);
    let from_chat = (picks.chat_permission).filter(|mode| *mode != bypass || shows_bypass);
    let (permission, chat_permission) =
        match shows_plan && next_permission(picks, harness, sources.settings, None) != plan {
            true => (None, plan),
            false => (picks.permission, from_chat),
        };
    let mut next = Picks {
        harness: Some(harness),
        permission,
        chat_permission,
        ..picks.clone()
    };
    match harness {
        Harness::Claude => {
            next.model = picks.model.clone().or_else(|| {
                row.and_then(|r| r.model.as_deref())
                    .map(|m| claude_model_key(m, &resolved.catalog))
            });
            next.effort = picks
                .effort
                .clone()
                .or_else(|| row.and_then(|r| r.effort.clone()));
        }
        Harness::Codex => {
            next.codex_model = picks
                .codex_model
                .clone()
                .or_else(|| row.and_then(|r| r.model.clone()));
            next.codex_effort = picks
                .codex_effort
                .clone()
                .or_else(|| row.and_then(|r| r.effort.clone()));
        }
        Harness::Antigravity => {
            next.antigravity_model = picks
                .antigravity_model
                .clone()
                .or_else(|| row.and_then(|r| r.model.clone()));
            next.antigravity_effort = picks
                .antigravity_effort
                .clone()
                .or_else(|| row.and_then(|r| r.effort.clone()));
        }
        Harness::Opencode => {
            next.opencode_model = picks
                .opencode_model
                .clone()
                .or_else(|| row.and_then(|r| r.model.clone()));
        }
    }
    next
}

/// A status-bar pick.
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
                let in_place = match harness {
                    Harness::Claude => true,
                    Harness::Antigravity => {
                        let current = self.controls.permission.map_or(mode, |p| p.mode);
                        let is_lead = facts.lead_harness.is_some()
                            || facts.starts_lead
                            || facts.row.is_some_and(|r| r.lead);
                        if is_lead {
                            !AgyPosture::for_lead(current)
                                .needs_relaunch(AgyPosture::for_lead(mode))
                        } else {
                            let stage = facts.row.map_or(facts.stage, |r| r.stage);
                            !AgyPosture::for_stage(stage, current)
                                .needs_relaunch(AgyPosture::for_stage(stage, mode))
                        }
                    }
                    Harness::Codex | Harness::Opencode => false,
                };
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
                Harness::Antigravity => Some(Plan {
                    confirm: None,
                    picks: Picks {
                        antigravity_effort: Some(key.clone()),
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
                    Harness::Antigravity => Some(Plan {
                        confirm: None,
                        picks: Picks {
                            antigravity_model: Some(id.into()),
                            ..picks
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
