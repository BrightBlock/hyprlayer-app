mod antigravity;
mod claude;
mod codex;
mod opencode;
mod probes;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Entity};
use hyprlayer_core::Harness;
use hyprlayer_core::antigravity::{AntigravityModel, AntigravityProbe};
use hyprlayer_core::claude::{ClaudeModel, ClaudeProbe};
use hyprlayer_core::codex::{CodexModel, CodexProbe};
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::{LeadModelSettings, ProviderSettings};
use hyprlayer_ui::brand::Brand;

use crate::connection::Connection;
use crate::io::Io;
use crate::query::Query;
use crate::status_controls::{NO_MODELS, NONE_LISTED};

pub use probes::CatalogProbes;

#[derive(Clone, Debug, PartialEq)]
pub struct ModelOption {
    pub key: String,
    pub label: String,
    pub hint: Option<String>,
    pub flag: Option<String>,
    pub description: Option<String>,
    pub efforts: Option<Vec<String>>,
    pub resolved_model: Option<String>,
    pub unlisted: bool,
    pub disabled: bool,
}

impl ModelOption {
    pub fn display(&self) -> String {
        match &self.hint {
            Some(hint) => format!("{} ({hint})", self.label),
            None => self.label.clone(),
        }
    }
}

pub const DEFAULT_MODEL_KEY: &str = "opus";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tier {
    pub key: String,
    pub label: String,
}

impl Tier {
    pub(super) fn new(key: &str, label: &str) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
        }
    }
}

pub const EFFORTS: [(&str, &str); 6] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
    ("ultracode", "Ultracode"),
];

pub const DEFAULT_EFFORT_KEY: &str = "high";
pub const ULTRACODE: &str = "ultracode";

pub(super) fn effort_label(key: &str) -> &str {
    match key {
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra high",
        "max" => "Max",
        "ultra" => "Ultra",
        other => other,
    }
}

pub fn unique<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    items.into_iter().fold(Vec::new(), |mut out, item| {
        if !out.contains(&item) {
            out.push(item);
        }
        out
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortRow {
    pub key: String,
    pub label: String,
    pub hint: Option<String>,
    pub disabled: Option<String>,
    pub accent: bool,
}

impl EffortRow {
    pub(super) fn from_tier(tier: Tier) -> Self {
        Self {
            key: tier.key,
            label: tier.label,
            hint: None,
            disabled: None,
            accent: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRow {
    pub key: String,
    pub label: String,
    pub hint: Option<String>,
    pub launch_value: Option<String>,
    pub efforts: Vec<EffortRow>,
    pub unlisted: bool,
    pub disabled: Option<String>,
    pub brand: Brand,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExtraGroup {
    pub key: &'static str,
    pub label: &'static str,
    pub brand: Brand,
    pub rows: Arc<[ModelRow]>,
    pub empty: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct ModelPickInputs<'a> {
    pub started: bool,
    pub pick: Option<&'a str>,
    pub row_model: Option<&'a str>,
    pub agent_claude_model: Option<&'a str>,
    pub agent_harness_model: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedModel {
    pub key: Option<String>,
    pub button_label: String,
    pub active_id: String,
    pub launch_value: Option<String>,
    pub override_value: Option<String>,
    pub efforts: Vec<EffortRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelSwitch {
    pub label: String,
    pub flag: String,
    pub effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PtyModelMenu {
    pub label: String,
    pub active: String,
    pub rows: Vec<ModelRow>,
    pub efforts: Vec<Tier>,
    pub effort_label: Option<String>,
}

pub trait ModelSource: Send + Sync {
    fn key_for_stored(&self, stored: &str) -> String {
        stored.to_string()
    }

    fn resolve_model(&self, rows: &[ModelRow], inputs: ModelPickInputs<'_>) -> ResolvedModel;

    fn resolve_effort(&self, _key: Option<&str>, _model_key: Option<&str>) -> Option<Tier> {
        None
    }

    fn effort_for_pick_op(&self, key: &str, _model_key: Option<&str>) -> Option<String> {
        Some(key.to_string())
    }

    fn switch_model(
        &self,
        _current_key: Option<&str>,
        _next_key: &str,
        _raw_effort: Option<&str>,
    ) -> Option<ModelSwitch> {
        None
    }

    fn pty_model_menu(
        &self,
        harness: Harness,
        rows: &[ModelRow],
        model: &str,
        _effort: Option<&str>,
    ) -> PtyModelMenu {
        PtyModelMenu {
            label: model.to_string(),
            active: format!("{}:{model}", harness.as_str()),
            rows: rows.to_vec(),
            efforts: Vec::new(),
            effort_label: None,
        }
    }

    fn pty_pick_model(&self, key: &str, reported_effort: Option<&str>) -> (String, Option<String>) {
        (key.to_string(), reported_effort.map(str::to_string))
    }

    fn configured_model_choices(&self) -> Vec<String>;

    fn agent_model_choices(&self) -> Vec<String> {
        Vec::new()
    }

    fn lead_choices(
        &self,
        configured: &LeadModelSettings,
        _preferred: Option<String>,
        _selected: &[String],
    ) -> (Vec<(String, String)>, Vec<Tier>) {
        let value = configured.model.clone().unwrap_or_default();
        (vec![(value.clone(), value)], Vec::new())
    }
}

#[derive(Clone)]
pub struct ProviderCatalog {
    pub harness: Harness,
    pub rows: Arc<[ModelRow]>,
    pub extra_group: Option<Arc<ExtraGroup>>,
    pub empty_when_installed: &'static str,
    source: Arc<dyn ModelSource>,
}

impl ProviderCatalog {
    pub(super) fn new(
        harness: Harness,
        rows: Arc<[ModelRow]>,
        extra_group: Option<Arc<ExtraGroup>>,
        empty_when_installed: &'static str,
        source: Arc<dyn ModelSource>,
    ) -> Self {
        Self {
            harness,
            rows,
            extra_group,
            empty_when_installed,
            source,
        }
    }

    pub fn key_for_stored(&self, stored: &str) -> String {
        self.source.key_for_stored(stored)
    }

    pub fn resolve_model(&self, inputs: ModelPickInputs<'_>) -> ResolvedModel {
        self.source.resolve_model(&self.rows, inputs)
    }

    pub fn resolve_effort(&self, key: Option<&str>, model_key: Option<&str>) -> Option<Tier> {
        self.source.resolve_effort(key, model_key)
    }

    pub fn effort_for_pick_op(&self, key: &str, model_key: Option<&str>) -> Option<String> {
        self.source.effort_for_pick_op(key, model_key)
    }

    pub fn switch_model(
        &self,
        current_key: Option<&str>,
        next_key: &str,
        raw_effort: Option<&str>,
    ) -> Option<ModelSwitch> {
        self.source.switch_model(current_key, next_key, raw_effort)
    }

    pub fn pty_model_menu(&self, model: &str, effort: Option<&str>) -> PtyModelMenu {
        self.source
            .pty_model_menu(self.harness, &self.rows, model, effort)
    }

    pub fn pty_pick_model(
        &self,
        key: &str,
        reported_effort: Option<&str>,
    ) -> (String, Option<String>) {
        self.source.pty_pick_model(key, reported_effort)
    }

    pub fn configured_model_choices(&self) -> Vec<String> {
        self.source.configured_model_choices()
    }

    pub fn agent_model_choices(&self) -> Vec<String> {
        self.source.agent_model_choices()
    }

    pub fn lead_choices(
        &self,
        configured: &LeadModelSettings,
        preferred: Option<String>,
        selected: &[String],
    ) -> (Vec<(String, String)>, Vec<Tier>) {
        self.source.lead_choices(configured, preferred, selected)
    }
}

#[derive(Clone, Default)]
pub struct ProbeSnapshot {
    claude: Option<Arc<Vec<ModelOption>>>,
    claude_answered: bool,
    codex: Option<Arc<Vec<CodexModel>>>,
    antigravity: Option<Arc<Vec<AntigravityModel>>>,
    opencode: Option<Arc<opencode::Index>>,
}

impl ProbeSnapshot {
    pub fn with_claude(live: &[ClaudeModel], answered: bool) -> Self {
        Self {
            claude: Some(Arc::new(claude::claude_models(
                (!live.is_empty()).then_some(live),
            ))),
            claude_answered: answered,
            ..Self::default()
        }
    }
}

pub fn build_catalogs(
    snapshot: &ProbeSnapshot,
    providers: Option<&ProviderSettings>,
) -> Arc<BTreeMap<Harness, ProviderCatalog>> {
    Arc::new(
        Harness::ALL
            .into_iter()
            .map(|harness| (harness, build_catalog(harness, snapshot, providers)))
            .collect(),
    )
}

pub fn build_catalog(
    harness: Harness,
    snapshot: &ProbeSnapshot,
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    match harness {
        Harness::Claude => {
            claude::build(snapshot.claude.clone(), snapshot.claude_answered, providers)
        }
        Harness::Codex => codex::build(snapshot.codex.clone(), providers),
        Harness::Antigravity => antigravity::build(snapshot.antigravity.clone(), providers),
        Harness::Opencode => opencode::build(snapshot.opencode.clone(), providers),
    }
}

pub fn from_settings(harness: Harness, providers: Option<&ProviderSettings>) -> ProviderCatalog {
    build_catalog(harness, &ProbeSnapshot::default(), providers)
}

pub(super) trait DynamicModel: Send + Sync {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn supported_efforts(&self) -> &[String];
}

pub(super) fn dynamic_rows<M: DynamicModel>(
    probe: &[M],
    selected: &[String],
    brand: Brand,
    efforts: fn(&[String]) -> Vec<Tier>,
) -> (Arc<[ModelRow]>, &'static str) {
    let ids: Vec<&str> = if selected.is_empty() {
        probe.iter().map(DynamicModel::id).collect()
    } else {
        selected.iter().map(String::as_str).collect()
    };
    let rows: Vec<ModelRow> = ids
        .into_iter()
        .map(|id| {
            let found = probe.iter().find(|m| m.id() == id);
            let label = found.map_or_else(|| id.to_string(), |m| m.display_name().to_string());
            let supported = found.map_or(&[][..], DynamicModel::supported_efforts);
            ModelRow {
                key: id.to_string(),
                label,
                hint: None,
                launch_value: Some(id.to_string()),
                efforts: efforts(supported)
                    .into_iter()
                    .map(EffortRow::from_tier)
                    .collect(),
                unlisted: false,
                disabled: None,
                brand,
            }
        })
        .collect();
    let empty = if selected.is_empty() {
        NONE_LISTED
    } else {
        NO_MODELS
    };
    (Arc::from(rows), empty)
}

pub(super) fn resolve_dynamic_model<M: DynamicModel>(
    harness: Harness,
    probe: &[M],
    default_model: Option<&str>,
    filter_empty_default: bool,
    first_row: Option<&str>,
    inputs: ModelPickInputs<'_>,
    efforts: fn(&[String]) -> Vec<Tier>,
) -> ResolvedModel {
    let default = if filter_empty_default {
        default_model.filter(|m| !m.is_empty())
    } else {
        default_model
    };
    let id = inputs
        .pick
        .or(inputs.row_model)
        .or(inputs.agent_harness_model)
        .or(default)
        .or(first_row)
        .map(str::to_string);
    let found = probe.iter().find(|m| Some(m.id()) == id.as_deref());
    let supported = found.map_or(&[][..], DynamicModel::supported_efforts);
    let button_label = id.as_deref().map_or_else(
        || "Select a model".into(),
        |m| found.map_or_else(|| m.to_string(), |f| f.display_name().to_string()),
    );
    ResolvedModel {
        button_label,
        active_id: id
            .as_ref()
            .map_or_else(String::new, |m| format!("{}:{m}", harness.as_str())),
        launch_value: id.clone(),
        override_value: inputs.pick.map(str::to_string),
        efforts: efforts(supported)
            .into_iter()
            .map(EffortRow::from_tier)
            .collect(),
        key: id,
    }
}

pub(super) fn dynamic_configured_choices(
    default_model: Option<&str>,
    selected: &[String],
) -> Vec<String> {
    let default = default_model
        .or_else(|| selected.first().map(String::as_str))
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    unique(
        default
            .into_iter()
            .chain(selected.iter().cloned())
            .filter(|id| !id.is_empty()),
    )
}

pub(super) fn trim_unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    unique(
        items
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    )
}

pub(super) fn dynamic_agent_choices<M: DynamicModel>(
    probe: &[M],
    default_model: Option<&str>,
    selected: &[String],
) -> Vec<String> {
    let from_settings = trim_unique(
        default_model
            .map(str::to_string)
            .into_iter()
            .chain(selected.iter().cloned()),
    );
    if from_settings.is_empty() {
        trim_unique(probe.iter().map(|m| m.id().to_string()))
    } else {
        from_settings
    }
}

pub(super) fn dynamic_lead_choices<M: DynamicModel>(
    probe: &[M],
    preferred: Option<String>,
    selected: &[String],
    configured: &LeadModelSettings,
    efforts: fn(&[String]) -> Vec<Tier>,
) -> (Vec<(String, String)>, Vec<Tier>) {
    let value = configured.model.clone().unwrap_or_default();
    let chosen = configured.model.as_deref().or(preferred.as_deref());
    let supported = probe
        .iter()
        .find(|m| Some(m.id()) == chosen)
        .map_or(&[][..], DynamicModel::supported_efforts);
    let display = |id: &str| {
        probe
            .iter()
            .find(|m| m.id() == id)
            .map_or_else(|| id.to_string(), |m| m.display_name().to_string())
    };
    let default = preferred.as_deref().map_or_else(
        || "Default".to_string(),
        |id| format!("Default ({})", display(id)),
    );
    let ids: Vec<&str> = match selected.is_empty() {
        true => probe.iter().map(DynamicModel::id).collect(),
        false => selected.iter().map(String::as_str).collect(),
    };
    let base: Vec<(String, String)> = std::iter::once((String::new(), default))
        .chain(ids.into_iter().map(|id| (id.to_string(), display(id))))
        .collect();
    let fallback =
        (!base.iter().any(|(v, _)| v == &value)).then(|| (value.clone(), display(&value)));
    let choices = base.into_iter().chain(fallback).collect();
    (choices, efforts(supported))
}

pub fn claude_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), ClaudeProbe>> {
    probes::claude_probe(connection, io, cx)
}

pub fn codex_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), CodexProbe>> {
    probes::codex_probe(connection, io, cx)
}

pub fn antigravity_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), AntigravityProbe>> {
    probes::antigravity_probe(connection, io, cx)
}

pub fn opencode_catalog<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), OpencodeCatalog>> {
    probes::opencode_catalog(connection, io, cx)
}

pub fn codex_stale(probe: &CodexProbe) -> Duration {
    codex::codex_stale(probe)
}

pub fn antigravity_stale(probe: &AntigravityProbe) -> Duration {
    antigravity::antigravity_stale(probe)
}

pub fn model_display_name(resolved: &str) -> Option<String> {
    claude::model_display_name(resolved)
}

pub fn claude_models(live: Option<&[ClaudeModel]>) -> Vec<ModelOption> {
    claude::claude_models(live)
}

pub fn model_option(key: &str, catalog: &[ModelOption]) -> ModelOption {
    claude::model_option(key, catalog)
}

pub fn known_model_keys(catalog: &[ModelOption]) -> Vec<String> {
    claude::known_model_keys(catalog)
}

pub fn normalize_visible_model_keys(keys: &[String], catalog: &[ModelOption]) -> Vec<String> {
    claude::normalize_visible_model_keys(keys, catalog)
}

pub fn codex_efforts(supported: &[String]) -> Vec<Tier> {
    codex::codex_efforts(supported)
}

pub fn antigravity_efforts(supported: &[String]) -> Vec<Tier> {
    antigravity::antigravity_efforts(supported)
}
