use std::collections::BTreeMap;
use std::sync::Arc;

use hyprlayer_client::session::transcript::is_terminal;
use hyprlayer_client::setup::resolve_lead_choice;
use hyprlayer_core::agent::{binary_kind, permission_change_in_place};
use hyprlayer_core::models::Session as Row;
use hyprlayer_core::process::binaries::{BinaryState, BinaryStatus};
use hyprlayer_core::settings::{AppSettings, LeadSettings, ProviderSettings};
use hyprlayer_core::{Harness, PermissionMode, SessionState, Stage};
use hyprlayer_proto::Features;

use crate::catalog::{EffortRow, ModelPickInputs, ModelRow, ProviderCatalog, Tier};
use crate::features::goals::{Launch, PERMISSIONS, permission_label, stage_permission};
use crate::features::session::composer::{AgentOverrides, ResolvedChatAgent};
use crate::features::session::store::{SessionEntry, is_busy};
use crate::format::harness_brand;

const LOCKED: &str =
    "Locked to this session's provider. Start a new agent to use a different provider";

const LEAD_LOCKED: &str = "The Lead's engine is set in Settings → Lead Engineer";

pub use crate::status_controls::{
    ChatAgentBadge, Choice, ContextUse, Controls, Group, Item, Permission, Pick,
};
use crate::status_controls::{NOT_INSTALLED, default_harness};
pub use crate::tabs::tree::Picks;

#[derive(Clone, Copy)]
pub struct Facts<'a> {
    pub lead_harness: Option<Harness>,
    pub starts_lead: bool,
    pub started: bool,
    pub row: Option<&'a Row>,
    pub entry: Option<&'a SessionEntry>,
    pub stage: Stage,
    pub agent: Option<&'a ResolvedChatAgent>,
}

#[derive(Clone, Copy)]
pub struct Sources<'a> {
    pub settings: Option<&'a AppSettings>,
    pub catalogs: &'a Arc<BTreeMap<Harness, ProviderCatalog>>,
    pub binaries: &'a [BinaryStatus],
    pub features: Features,
}

fn empty_note(
    harness: Harness,
    installed_note: &'static str,
    binaries: &[BinaryStatus],
) -> &'static str {
    let kind = binary_kind(harness);
    match binaries.iter().find(|b| b.kind == kind) {
        Some(b) if b.state != BinaryState::Ok => NOT_INSTALLED,
        _ => installed_note,
    }
}

pub struct Resolved {
    pub controls: Controls,
    pub launch: Launch,
    pub agent_overrides: AgentOverrides,
    catalogs: Arc<BTreeMap<Harness, ProviderCatalog>>,
    active_model_key: Option<String>,
    relaunch_state: BTreeMap<Harness, (Option<String>, Option<String>)>,
    requested: Option<PermissionMode>,
    locked: Option<String>,
    row_harness: Option<Harness>,
    never_launched: bool,
}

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
                .filter(|_| harness.takes_permission_mode())
        })
        .or_else(|| {
            agent
                .and_then(|a| a.permission_mode)
                .filter(|_| harness.takes_permission_mode())
        })
        .or_else(|| plans_by_default.then_some(PermissionMode::Plan))
}

fn effective_chat_harness(
    picks: &Picks,
    facts: Facts,
    sources: Sources,
    never_launched: bool,
    row_harness: Option<Harness>,
    agent: Option<&ResolvedChatAgent>,
) -> Harness {
    let chosen = match never_launched {
        true => picks.harness.or(row_harness),
        false => row_harness.or(picks.harness),
    }
    .or_else(|| agent.and_then(|a| a.harness))
    .or(facts.lead_harness)
    .unwrap_or_else(|| default_harness(sources.settings));
    if facts.started {
        return chosen;
    }
    if facts.starts_lead {
        resolve_lead_choice(Some(chosen), &sources.features).shown
    } else {
        Harness::parse(sources.features.or_claude(chosen.as_str()))
    }
}

fn raw_effort_for(
    picks: &Picks,
    row: Option<&Row>,
    agent: Option<&ResolvedChatAgent>,
    providers: Option<&ProviderSettings>,
    harness: Harness,
) -> Option<String> {
    picks
        .effort(harness)
        .map(str::to_string)
        .or_else(|| {
            row.filter(|r| r.harness == harness)
                .and_then(|r| r.effort.clone())
        })
        .or_else(|| agent.and_then(|a| a.effort.clone()))
        .or_else(|| {
            providers
                .and_then(|p| {
                    p.saved(harness, hyprlayer_core::settings::OpencodeDefault::OwnOnly)
                        .effort
                })
                .map(str::to_string)
        })
}

fn model_inputs<'a>(
    picks: &'a Picks,
    facts: Facts<'a>,
    agent: Option<&'a ResolvedChatAgent>,
    harness: Harness,
) -> ModelPickInputs<'a> {
    ModelPickInputs {
        started: facts.started,
        pick: picks.model(harness),
        row_model: facts
            .row
            .filter(|r| r.harness == harness)
            .and_then(|r| r.model.as_deref()),
        agent_claude_model: agent.and_then(|a| a.claude_model.as_deref()),
        agent_harness_model: agent
            .and_then(|a| a.harness_models.get(harness.as_str()))
            .map(String::as_str),
    }
}

fn model_row_item(
    harness: Harness,
    row: &ModelRow,
    locked: Option<&str>,
    starts_lead: bool,
) -> Item {
    let lock_reason = || {
        let vendor = harness.model_vendor(Some(&row.key));
        (locked.is_some() && vendor != locked).then(|| match starts_lead {
            true => LEAD_LOCKED.into(),
            false => LOCKED.into(),
        })
    };
    Item {
        hint: row.hint.clone(),
        brand: Some(row.brand),
        disabled: row.disabled.clone().or_else(lock_reason),
        ..Item::new(
            format!("{}:{}", harness.as_str(), row.key),
            row.label.clone(),
        )
    }
}

fn build_groups(sources: Sources, locked: Option<&str>, starts_lead: bool) -> Vec<Group> {
    Harness::ALL
        .into_iter()
        .filter(|h| sources.features.supports_harness(h.as_str()))
        .flat_map(|harness| {
            let catalog = &sources.catalogs[&harness];
            let (unlisted, listed): (Vec<&ModelRow>, Vec<&ModelRow>) =
                catalog.rows.iter().partition(|m| m.unlisted);
            let to_item = |m: &ModelRow| model_row_item(harness, m, locked, starts_lead);
            let primary = Group {
                key: harness.as_str(),
                label: harness.full_name(),
                brand: harness_brand(harness.as_str()),
                items: listed.into_iter().map(to_item).collect(),
                more: unlisted.into_iter().map(to_item).collect(),
                empty: empty_note(harness, catalog.empty_when_installed, sources.binaries),
            };
            let extra = catalog.extra_group.as_ref().map(|g| Group {
                key: g.key,
                label: g.label,
                brand: g.brand,
                items: g.rows.iter().map(to_item).collect(),
                more: Vec::new(),
                empty: g.empty,
            });
            std::iter::once(primary).chain(extra)
        })
        .collect()
}

fn build_effort_control(
    resolved: Option<&Tier>,
    efforts: Vec<EffortRow>,
) -> Option<(Choice, Vec<Item>)> {
    (!efforts.is_empty()).then(|| {
        let choice = Choice {
            label: resolved.map_or_else(|| "Default".into(), |e| e.label.clone()),
            active: resolved.map_or_else(String::new, |e| e.key.clone()),
        };
        let items = efforts
            .into_iter()
            .map(|e| Item {
                hint: e.hint,
                disabled: e.disabled,
                accent: e.accent,
                ..Item::new(e.key, e.label)
            })
            .collect();
        (choice, items)
    })
}

fn relaunch_states(
    picks: &Picks,
    facts: Facts,
    agent: Option<&ResolvedChatAgent>,
    providers: Option<&ProviderSettings>,
    catalogs: &BTreeMap<Harness, ProviderCatalog>,
) -> BTreeMap<Harness, (Option<String>, Option<String>)> {
    Harness::ALL
        .into_iter()
        .filter(|h| h.relaunches_on_model_switch())
        .map(|h| {
            let model = catalogs[&h].resolve_model(model_inputs(picks, facts, agent, h));
            let effort = raw_effort_for(picks, facts.row, agent, providers, h);
            (h, (model.key, effort))
        })
        .collect()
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
    let row_harness = facts
        .row
        .map(|r| r.harness)
        .or(facts.entry.and_then(|e| e.harness));
    let harness = effective_chat_harness(picks, facts, sources, never_launched, row_harness, agent);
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
    let active_catalog = &sources.catalogs[&harness];
    let active_model = active_catalog.resolve_model(model_inputs(picks, facts, agent, harness));
    let raw_effort = raw_effort_for(picks, facts.row, agent, providers, harness);
    let resolved_effort =
        active_catalog.resolve_effort(raw_effort.as_deref(), active_model.key.as_deref());
    let locked = ((started && !never_launched) || facts.starts_lead)
        .then(|| {
            harness
                .model_vendor(active_model.key.as_deref())
                .map(str::to_string)
        })
        .flatten();
    let groups = build_groups(sources, locked.as_deref(), facts.starts_lead);
    let effort_control = build_effort_control(resolved_effort.as_ref(), active_model.efforts);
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
        permission: harness.takes_permission_mode().then_some(Permission {
            mode,
            planning: entry.is_some_and(|e| e.live && e.planning),
        }),
        choices: None,
        model: Some(Choice {
            label: active_model.button_label,
            active: active_model.active_id,
        }),
        groups,
        effort: effort_control,
        restart: false,
    };
    let agent_overrides = AgentOverrides {
        harness: picks.harness,
        model: active_model.override_value,
        effort: picks
            .effort(harness)
            .and_then(|e| active_catalog.resolve_effort(Some(e), active_model.key.as_deref()))
            .map(|t| t.key),
        permission: picks.permission.or_else(|| {
            picks
                .chat_permission
                .filter(|_| harness.takes_permission_mode())
        }),
    };
    let launch = Launch {
        harness,
        model: active_model.launch_value,
        effort: resolved_effort.map(|e| e.key),
        permission: requested,
    };
    Resolved {
        controls,
        launch,
        agent_overrides,
        relaunch_state: relaunch_states(picks, facts, agent, providers, sources.catalogs),
        catalogs: Arc::clone(sources.catalogs),
        active_model_key: active_model.key,
        requested,
        locked,
        row_harness,
        never_launched,
    }
}

pub fn lead_picks(picks: &Picks, lead: &LeadSettings, project: &str, sources: Sources) -> Picks {
    let providers = sources
        .settings
        .map_or_else(Default::default, |s| s.providers.clone());
    let harness = resolve_lead_choice(Some(lead.harness(project)), &sources.features).shown;
    let chosen = lead.launch_model(harness, &providers);
    let catalog = &sources.catalogs[&harness];
    let default_model = chosen.model.map(|m| catalog.key_for_stored(&m));
    let model = picks.model(harness).map(str::to_string).or(default_model);
    let effort = picks.effort(harness).map(str::to_string).or(chosen.effort);
    let permission = picks
        .permission
        .or(picks.chat_permission)
        .or(Some(lead.permission_mode()));
    Picks {
        harness: Some(harness),
        permission,
        ..picks.clone()
    }
    .with_model_pick(harness, model, effort)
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
    let from_chat = picks
        .chat_permission
        .filter(|mode| *mode != bypass || shows_bypass);
    let (permission, chat_permission) =
        match shows_plan && next_permission(picks, harness, sources.settings, None) != plan {
            true => (None, plan),
            false => (picks.permission, from_chat),
        };
    let catalog = &resolved.catalogs[&harness];
    let row_model = row
        .and_then(|r| r.model.as_deref())
        .map(|m| catalog.key_for_stored(m));
    let model = picks.model(harness).map(str::to_string).or(row_model);
    let effort = picks
        .effort(harness)
        .map(str::to_string)
        .or_else(|| row.and_then(|r| r.effort.clone()));
    Picks {
        harness: Some(harness),
        permission,
        chat_permission,
        ..picks.clone()
    }
    .with_model_pick(harness, model, effort)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Confirm {
    pub title: &'static str,
    pub message: String,
    pub action: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Permission {
        mode: PermissionMode,
        in_place: bool,
    },
    RelaunchModel {
        flag: String,
        effort: Option<String>,
        mode: Option<PermissionMode>,
    },
    Model(String),
    Effort(Option<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub confirm: Option<Confirm>,
    pub picks: Picks,
    pub op: Option<Op>,
}

impl Resolved {
    pub fn plan(&self, picks: &Picks, facts: Facts, pick: Pick) -> Option<Plan> {
        let started = facts.started;
        let live = facts.entry.is_some_and(live);
        let busy = live && facts.entry.is_some_and(|e| is_busy(&e.view));
        let harness = self.controls.harness.unwrap_or_default();
        match pick {
            Pick::Permission(mode) => {
                Some(self.plan_permission(picks, facts, harness, mode, started, busy))
            }
            Pick::Effort(key) => Some(self.plan_effort(picks, harness, key, started)),
            Pick::Model(namespaced) => self.plan_model(picks, &namespaced, started, busy),
        }
    }

    fn plan_permission(
        &self,
        picks: &Picks,
        facts: Facts,
        harness: Harness,
        mode: PermissionMode,
        started: bool,
        busy: bool,
    ) -> Plan {
        let current = self.controls.permission.map_or(mode, |p| p.mode);
        let is_lead =
            facts.lead_harness.is_some() || facts.starts_lead || facts.row.is_some_and(|r| r.lead);
        let stage = facts.row.map_or(facts.stage, |r| r.stage);
        let in_place = permission_change_in_place(harness, is_lead, stage, current, mode);
        let changes = facts.entry.and_then(|e| e.permission_mode) != Some(mode);
        Plan {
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
            // WHY: a session that isn't live still records the mode for its next launch.
            op: started.then_some(Op::Permission { mode, in_place }),
        }
    }

    fn plan_effort(&self, picks: &Picks, harness: Harness, key: String, started: bool) -> Plan {
        let catalog = &self.catalogs[&harness];
        let row_takes = !harness.relaunches_on_model_switch()
            || !self.never_launched
            || self.row_harness == Some(harness);
        let value = catalog.effort_for_pick_op(&key, self.active_model_key.as_deref());
        Plan {
            confirm: None,
            picks: picks.clone().with_effort(harness, Some(key)),
            op: (started && row_takes).then_some(Op::Effort(value)),
        }
    }

    fn plan_model(
        &self,
        picks: &Picks,
        namespaced: &str,
        started: bool,
        busy: bool,
    ) -> Option<Plan> {
        let (picked, id) = namespaced.split_once(':')?;
        let picked = Harness::parse(picked);
        if self.locked.is_some() && picked.model_vendor(Some(id)) != self.locked.as_deref() {
            return None;
        }
        let picks = Picks {
            harness: Some(picked),
            ..picks.clone()
        };
        if picked.relaunches_on_model_switch() {
            Some(self.relaunch_model(picks, picked, id, started, busy))
        } else {
            Some(Plan {
                confirm: None,
                picks: picks.with_model(picked, Some(id.into())),
                op: started.then(|| Op::Model(id.into())),
            })
        }
    }

    fn relaunch_model(
        &self,
        picks: Picks,
        harness: Harness,
        key: &str,
        started: bool,
        busy: bool,
    ) -> Plan {
        let (current_key, raw_effort) = self
            .relaunch_state
            .get(&harness)
            .map_or((None, None), |(k, e)| (k.as_deref(), e.as_deref()));
        let Some(next) = self.catalogs[&harness].switch_model(current_key, key, raw_effort) else {
            return Plan {
                confirm: None,
                picks,
                op: None,
            };
        };
        let row_takes = !self.never_launched || self.row_harness == Some(harness);
        Plan {
            confirm: busy.then(|| Confirm {
                title: "Switch model?",
                message: format!(
                    "Restart this session to switch to {}? The active turn will be interrupted.",
                    next.label
                ),
                action: "Switch model",
            }),
            op: (started && row_takes).then_some(Op::RelaunchModel {
                flag: next.flag,
                effort: next.effort,
                mode: self.requested,
            }),
            picks: picks.with_model(harness, Some(key.into())),
        }
    }
}
