//! The harnesses' model catalogs (`lib/domain/models.ts`) and the reads that fill them, for
//! Settings and the status bar's session controls.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, AppContext as _, Context, Entity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::Harness;
use hyprlayer_core::antigravity::{AntigravityModel, AntigravityProbe};
use hyprlayer_core::claude::{ClaudeModel, ClaudeProbe};
use hyprlayer_core::codex::{CodexModel, CodexProbe};
use hyprlayer_core::opencode::catalog::{CatalogProvider, OpencodeCatalog};
use hyprlayer_core::opencode::support::opencode_model_is_supported;
use hyprlayer_core::process::binaries::{BinaryState, BinaryStatus};
use hyprlayer_core::settings::{LeadModelSettings, ProviderSettings};
use hyprlayer_proto::Features;
use hyprlayer_ui::brand::Brand;

use crate::connection::Connection;
use crate::events::Topic;
use crate::io::Io;
use crate::query::{Fetch, Query, fetch, sign_in_stale};
use crate::services::Services;
use crate::status_controls::{NO_MODELS, NONE_LISTED, NONE_PICKED};

fn observed<T: 'static, V: Send + 'static>(
    topics: &'static [Topic],
    read: Fetch<(), V>,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), V>> {
    let (connection, io) = (connection.clone(), io.clone());
    let query = cx.new(|cx| Query::new((), topics, read, connection, io, cx));
    cx.observe(&query, |_, _, cx| cx.notify()).detach();
    query
}

/// `claude_probe`, shared through `Services` and refreshed when binaries change; the caller
/// re-renders on each read.
pub fn claude_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), ClaudeProbe>> {
    if let Some(services) = cx.try_global::<crate::services::Services>().cloned() {
        let probe = services.claude_probe(cx);
        cx.observe(&probe, |_, _, cx| cx.notify()).detach();
        return probe;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move { c.claude_probe().await });
    let probe = observed(&[Topic::Binaries], read, connection, io, cx);
    probe.update(cx, |q, cx| {
        q.reread_on_focus(|p: &ClaudeProbe| sign_in_stale(!p.models.is_empty()), cx)
    });
    probe
}

pub fn codex_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), CodexProbe>> {
    if let Some(services) = cx.try_global::<crate::services::Services>().cloned() {
        let probe = services.codex_probe(cx);
        cx.observe(&probe, |_, _, cx| cx.notify()).detach();
        return probe;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move { c.codex_probe().await });
    let probe = observed(&[], read, connection, io, cx);
    probe.update(cx, |q, cx| q.reread_on_focus(codex_stale, cx));
    probe
}

pub fn codex_stale(probe: &CodexProbe) -> Duration {
    sign_in_stale(probe.auth.method.is_some())
}

pub fn antigravity_probe<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), AntigravityProbe>> {
    if let Some(services) = cx.try_global::<crate::services::Services>().cloned() {
        // server-compat: gated on antigravity_harness
        let probe = services.antigravity_probe(cx);
        cx.observe(&probe, |_, _, cx| cx.notify()).detach();
        return probe;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move {
        if !c.server_features().antigravity_harness {
            return Ok(AntigravityProbe::default());
        }
        // server-compat: gated on antigravity_harness
        c.antigravity_probe().await
    });
    let probe = observed(&[], read, connection, io, cx);
    probe.update(cx, |q, cx| q.reread_on_focus(antigravity_stale, cx));
    probe
}

pub fn antigravity_stale(probe: &AntigravityProbe) -> Duration {
    sign_in_stale(probe.signed_in)
}

/// `opencode_catalog(false)`: the cached catalog, shared through `Services`, never a forced refetch.
pub fn opencode_catalog<T: 'static>(
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> Entity<Query<(), OpencodeCatalog>> {
    if let Some(services) = cx.try_global::<crate::services::Services>().cloned() {
        let catalog = services.opencode_catalog(cx);
        cx.observe(&catalog, |_, _, cx| cx.notify()).detach();
        return catalog;
    }
    let read = fetch(|c: Arc<RpcClient>, ()| async move { c.opencode_catalog(false).await });
    observed(&[], read, connection, io, cx)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelOption {
    pub key: String,
    pub label: String,
    pub hint: Option<String>,
    pub flag: Option<String>,
    pub description: Option<String>,
    /// `None` for a preset no live entry describes, which offers every tier.
    pub efforts: Option<Vec<String>>,
    pub resolved_model: Option<String>,
    /// A legacy model the live catalog no longer lists.
    pub unlisted: bool,
    pub disabled: bool,
}

impl ModelOption {
    /// `modelOptions`' label.
    pub fn display(&self) -> String {
        match &self.hint {
            Some(hint) => format!("{} ({hint})", self.label),
            None => self.label.clone(),
        }
    }
}

pub const DEFAULT_MODEL_KEY: &str = "opus";

/// (key, label, hint, flag)
type Preset = (
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
);

const FALLBACK_MODELS: [Preset; 5] = [
    ("opus", "Opus 5", Some("1M"), None),
    ("sonnet", "Sonnet 5", None, Some("sonnet")),
    ("sonnet-1m", "Sonnet 5", Some("1M"), Some("sonnet[1m]")),
    ("haiku", "Haiku 4.5", None, Some("haiku")),
    ("fable", "Fable 5", Some("1M"), Some("fable")),
];

const LEGACY_MODELS: [Preset; 9] = [
    ("sonnet-4-6", "Sonnet 4.6", None, Some("claude-sonnet-4-6")),
    (
        "sonnet-4-6-1m",
        "Sonnet 4.6",
        Some("1M"),
        Some("claude-sonnet-4-6[1m]"),
    ),
    ("opus-4-8", "Opus 4.8", None, Some("claude-opus-4-8")),
    (
        "opus-4-8-1m",
        "Opus 4.8",
        Some("1M"),
        Some("claude-opus-4-8[1m]"),
    ),
    ("opus-4-7", "Opus 4.7", None, Some("claude-opus-4-7")),
    (
        "opus-4-7-1m",
        "Opus 4.7",
        Some("1M"),
        Some("claude-opus-4-7[1m]"),
    ),
    ("opus-4-6", "Opus 4.6", None, Some("claude-opus-4-6")),
    (
        "opus-4-6-1m",
        "Opus 4.6",
        Some("1M"),
        Some("claude-opus-4-6[1m]"),
    ),
    ("opus-4-1", "Opus 4.1", None, Some("claude-opus-4-1")),
];

fn presets() -> impl Iterator<Item = &'static Preset> {
    FALLBACK_MODELS.iter().chain(LEGACY_MODELS.iter())
}

fn preset_option(&(key, label, hint, flag): &Preset) -> ModelOption {
    ModelOption {
        key: key.into(),
        label: label.into(),
        hint: hint.map(Into::into),
        flag: flag.map(Into::into),
        description: None,
        efforts: None,
        resolved_model: None,
        unlisted: false,
        disabled: false,
    }
}

/// `claude-opus-4-8-20260101[1m]` → `Opus 4.8`; `None` for an id that isn't family-version.
pub fn model_display_name(resolved: &str) -> Option<String> {
    let bare = bare_model_id(resolved);
    let bare = bare.trim_prefix("claude-");
    let mut parts = bare.split('-');
    let family = parts.next()?;
    let version: Vec<&str> = parts.collect();
    if family.is_empty()
        || !family.bytes().all(|b| b.is_ascii_lowercase())
        || !version
            .iter()
            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let name = family[..1].to_ascii_uppercase() + &family[1..];
    Some(if version.is_empty() {
        name
    } else {
        format!("{name} {}", version.join("."))
    })
}

/// Without a trailing `[...]` or `-YYYYMMDD[-vN]`.
fn bare_model_id(id: &str) -> &str {
    strip_date(strip_bracket(id))
}

fn strip_bracket(id: &str) -> &str {
    match (id.strip_suffix(']'), id.rfind('[')) {
        (Some(inner), Some(open)) if !inner[open + 1..].contains(']') => &id[..open],
        _ => id,
    }
}

fn strip_date(id: &str) -> &str {
    let base = match id.rfind("-v") {
        Some(i) if i + 2 < id.len() && id[i + 2..].bytes().all(|b| b.is_ascii_digit()) => &id[..i],
        _ => id,
    };
    let b = base.as_bytes();
    if b.len() >= 9 && b[b.len() - 9] == b'-' && b[b.len() - 8..].iter().all(u8::is_ascii_digit) {
        &base[..base.len() - 9]
    } else {
        id
    }
}

fn one_million(ids: &[Option<&str>]) -> bool {
    ids.iter().flatten().any(|id| id.contains("[1m]"))
}

fn preset_key_by_flag(m: &ClaudeModel) -> Option<&'static str> {
    let Some(flag) = m.flag.as_deref() else {
        return Some(DEFAULT_MODEL_KEY);
    };
    presets().find(|p| p.3 == Some(flag)).map(|p| p.0)
}

fn preset_key_by_name(m: &ClaudeModel, one_million: bool) -> Option<&'static str> {
    let name = model_display_name(m.resolved_model.as_deref()?)?;
    presets()
        .find(|p| p.3.is_some() && p.1 == name && (p.2 == Some("1M")) == one_million)
        .map(|p| p.0)
}

fn live_model_options(models: &[ClaudeModel]) -> Vec<ModelOption> {
    // Every flag key is claimed before any model falls back to a name, flag or id.
    let by_flag: Vec<Option<String>> = models
        .iter()
        .scan(HashSet::new(), |taken, m| {
            Some(
                preset_key_by_flag(m)
                    .filter(|k| taken.insert(*k))
                    .map(str::to_string),
            )
        })
        .collect();
    let taken: HashSet<String> = by_flag.iter().flatten().cloned().collect();
    let keys: Vec<Option<String>> = models
        .iter()
        .zip(by_flag)
        .scan(taken, |taken, (m, key)| {
            Some(key.or_else(|| {
                let wide = one_million(&[m.flag.as_deref(), m.resolved_model.as_deref()]);
                let by_name = preset_key_by_name(m, wide).map(str::to_string);
                [by_name, m.flag.clone(), m.resolved_model.clone()]
                    .into_iter()
                    .flatten()
                    .find(|c| !c.is_empty() && !taken.contains(c))
                    .inspect(|k| _ = taken.insert(k.clone()))
            }))
        })
        .collect();
    models
        .iter()
        .zip(keys)
        .filter_map(|(m, key)| {
            let key = key?;
            let wide = one_million(&[m.flag.as_deref(), m.resolved_model.as_deref()]);
            let is_default = m.flag.is_none();
            let name = m
                .resolved_model
                .as_deref()
                .and_then(model_display_name)
                .unwrap_or_else(|| strip_disabled(&m.display_name).to_string());
            let hint = [is_default.then(|| name.clone()), wide.then(|| "1M".into())]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
            Some(ModelOption {
                key,
                label: if is_default { "Default".into() } else { name },
                hint: (!hint.is_empty()).then_some(hint),
                flag: m.flag.clone(),
                description: m.description.clone(),
                efforts: Some(m.supported_effort_levels.clone()),
                resolved_model: m.resolved_model.clone(),
                unlisted: false,
                disabled: m.disabled,
            })
        })
        .collect()
}

/// A trailing ` (disabled)`, any case.
fn strip_disabled(name: &str) -> &str {
    const SUFFIX: &str = "(disabled)";
    match name.len().checked_sub(SUFFIX.len()) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(SUFFIX) => {
            name[..at].trim_end()
        }
        _ => name,
    }
}

/// `claudeModels`: the probe's live list (or the fallback before it answers), then the legacy
/// presets it doesn't list.
pub fn claude_models(live: Option<&[ClaudeModel]>) -> Vec<ModelOption> {
    let live = live.filter(|l| !l.is_empty());
    let current: Vec<ModelOption> = match live {
        Some(models) => live_model_options(models),
        None => FALLBACK_MODELS.iter().map(preset_option).collect(),
    };
    let flags: HashSet<Option<String>> = current.iter().map(|m| m.flag.clone()).collect();
    let keys: HashSet<String> = current.iter().map(|m| m.key.clone()).collect();
    let legacy = LEGACY_MODELS
        .iter()
        .filter(|p| !flags.contains(&p.3.map(str::to_string)) && !keys.contains(p.0))
        .map(|p| ModelOption {
            unlisted: live.is_some(),
            ..preset_option(p)
        });
    current.into_iter().chain(legacy).collect()
}

/// `modelOption`: the catalog's entry, a preset's, or the key standing for itself; no key is the
/// first one offered.
pub fn model_option(key: &str, catalog: &[ModelOption]) -> ModelOption {
    if key.is_empty() {
        return catalog
            .iter()
            .find(|m| !m.disabled)
            .or(catalog.first())
            .cloned()
            .unwrap_or_else(|| preset_option(&FALLBACK_MODELS[0]));
    }
    catalog
        .iter()
        .find(|m| m.key == key)
        .cloned()
        .or_else(|| presets().find(|p| p.0 == key).map(preset_option))
        .unwrap_or_else(|| ModelOption {
            key: key.into(),
            label: key.into(),
            hint: None,
            flag: Some(key.into()),
            description: None,
            efforts: None,
            resolved_model: None,
            unlisted: false,
            disabled: false,
        })
}

pub fn shown_model_name(model: &ModelOption, listed: bool) -> String {
    let name = |id: &Option<String>| id.as_deref().and_then(model_display_name);
    let versioned = || name(&model.flag).filter(|name| name.contains(' '));
    let family = || {
        model
            .label
            .split(' ')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    name(&model.resolved_model)
        .or_else(|| model.efforts.is_some().then(|| model.label.clone()))
        .or_else(versioned)
        .or_else(|| listed.then(family))
        .unwrap_or_default()
}

/// `resumeModelFlag`: what claude's `--model` takes for a pick.
pub fn resume_flag(model: &ModelOption) -> String {
    model
        .flag
        .clone()
        .or_else(|| model.resolved_model.clone())
        .unwrap_or_else(|| "claude-opus-5".into())
}

/// `claudeModelKey`: the catalog key for a launch's model flag or id; an unknown one stays as given.
pub fn claude_model_key(flag_or_id: &str, catalog: &[ModelOption]) -> String {
    let is = |m: &&ModelOption| {
        m.key == flag_or_id
            || m.flag.as_deref() == Some(flag_or_id)
            || m.resolved_model.as_deref() == Some(flag_or_id)
    };
    let bare = bare_model_id(flag_or_id);
    catalog
        .iter()
        .find(is)
        .or_else(|| {
            catalog.iter().find(|m| {
                m.resolved_model
                    .as_deref()
                    .is_some_and(|r| bare_model_id(r) == bare)
            })
        })
        .map_or_else(|| flag_or_id.to_string(), |m| m.key.clone())
}

/// The items in first-seen order, without repeats.
pub fn unique<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    items.into_iter().fold(Vec::new(), |mut out, item| {
        if !out.contains(&item) {
            out.push(item);
        }
        out
    })
}

pub fn known_model_keys(catalog: &[ModelOption]) -> Vec<String> {
    unique(
        catalog
            .iter()
            .map(|m| m.key.clone())
            .chain(presets().map(|p| p.0.to_string())),
    )
}

/// Known keys in catalog order, then the custom ones in the order given.
pub fn normalize_visible_model_keys(keys: &[String], catalog: &[ModelOption]) -> Vec<String> {
    let seen = unique(keys.iter().filter(|k| !k.is_empty()));
    let known = known_model_keys(catalog);
    let custom: Vec<String> = seen
        .iter()
        .filter(|k| !known.contains(k))
        .map(|k| (*k).clone())
        .collect();
    known
        .into_iter()
        .filter(|k| seen.contains(&k))
        .chain(custom)
        .collect()
}

/// `visibleModels`: Settings' picks (every enabled model when none were made), plus the
/// disabled ones, which show greyed.
pub fn visible_models(keys: Option<&[String]>, catalog: &[ModelOption]) -> Vec<ModelOption> {
    let visible = match keys {
        Some(keys) => normalize_visible_model_keys(keys, catalog),
        None => catalog
            .iter()
            .filter(|m| !m.disabled)
            .map(|m| m.key.clone())
            .collect(),
    };
    let shown: Vec<String> = unique(
        visible
            .into_iter()
            .chain(catalog.iter().filter(|m| m.disabled).map(|m| m.key.clone())),
    );
    normalize_visible_model_keys(&shown, catalog)
        .iter()
        .map(|key| model_option(key, catalog))
        .collect()
}

/// An effort tier: its key and its label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tier {
    pub key: String,
    pub label: String,
}

impl Tier {
    fn new(key: &str, label: &str) -> Self {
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

/// `effortOption`: an unknown key is High.
fn effort_tier(key: Option<&str>) -> Tier {
    let (k, l) = EFFORTS
        .iter()
        .find(|(k, _)| Some(*k) == key)
        .unwrap_or(&EFFORTS[2]);
    Tier::new(k, l)
}

fn named_tier(key: &str) -> Tier {
    EFFORTS
        .iter()
        .find(|(k, _)| *k == key)
        .map_or_else(|| Tier::new(key, key), |(k, l)| Tier::new(k, l))
}

const ULTRACODE_MODEL_KEYS: [&str; 8] = [
    "opus",
    "sonnet",
    "sonnet-1m",
    "fable",
    "opus-4-8",
    "opus-4-8-1m",
    "opus-4-7",
    "opus-4-7-1m",
];

pub fn supports_ultracode(model: &ModelOption) -> bool {
    match &model.efforts {
        Some(efforts) => efforts.iter().any(|e| e == "xhigh"),
        None => ULTRACODE_MODEL_KEYS.contains(&model.key.as_str()),
    }
}

/// `effortsForModel`: the model's tiers, Ultracode with xhigh; none hides the picker.
pub fn efforts_for(model: &ModelOption) -> Vec<Tier> {
    match &model.efforts {
        None => EFFORTS.iter().map(|(k, l)| Tier::new(k, l)).collect(),
        Some(efforts) => {
            let ultracode = efforts
                .iter()
                .any(|e| e == "xhigh")
                .then(|| effort_tier(Some(ULTRACODE)));
            efforts
                .iter()
                .map(|k| named_tier(k))
                .chain(ultracode)
                .collect()
        }
    }
}

/// `effectiveEffort`: the pick clamped to what the model takes.
pub fn effective_effort(key: Option<&str>, model: &ModelOption) -> Option<Tier> {
    let efforts = model.efforts.as_deref();
    if efforts.is_some_and(<[String]>::is_empty) {
        return None;
    }
    if let Some(key) = key.filter(|k| efforts.is_some_and(|e| e.iter().any(|x| x == k))) {
        return Some(named_tier(key));
    }
    let effort = match effort_tier(key) {
        e if e.key == ULTRACODE && supports_ultracode(model) => return Some(e),
        e if e.key == ULTRACODE => effort_tier(Some(DEFAULT_EFFORT_KEY)),
        e => e,
    };
    let Some(efforts) = efforts.filter(|e| !e.contains(&effort.key)) else {
        return Some(effort);
    };
    if efforts.iter().any(|e| e == DEFAULT_EFFORT_KEY) {
        return Some(effort_tier(Some(DEFAULT_EFFORT_KEY)));
    }
    let top = EFFORTS
        .iter()
        .rev()
        .find(|(k, _)| efforts.iter().any(|e| e == k))
        .map(|(k, _)| *k)
        .or(efforts.last().map(String::as_str))?;
    Some(named_tier(top))
}

pub fn codex_effort_label(key: &str) -> &str {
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

const DEFAULT_CODEX_EFFORT_KEY: &str = "medium";

/// `codexEfforts`: the efforts the model offers, else Codex's four.
pub fn codex_efforts(supported: &[String]) -> Vec<Tier> {
    let keys: Vec<&str> = if supported.is_empty() {
        vec!["low", "medium", "high", "xhigh"]
    } else {
        supported.iter().map(String::as_str).collect()
    };
    keys.into_iter()
        .map(|k| Tier::new(k, codex_effort_label(k)))
        .collect()
}

/// `resolveCodexEffort`: the pick if offered, else Medium, else the first.
pub fn resolve_codex_effort(key: Option<&str>, supported: &[String]) -> Tier {
    let options = codex_efforts(supported);
    let find = |k: &str| options.iter().find(|e| e.key == k).cloned();
    key.and_then(find)
        .or_else(|| find(DEFAULT_CODEX_EFFORT_KEY))
        .unwrap_or_else(|| options[0].clone())
}

const ANTIGRAVITY_EFFORT_ORDER: [&str; 7] =
    ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

pub fn antigravity_efforts(supported: &[String]) -> Vec<Tier> {
    if supported.is_empty() {
        return Vec::new();
    }
    let known = ANTIGRAVITY_EFFORT_ORDER
        .into_iter()
        .filter(|k| supported.iter().any(|s| s == k));
    let unknown = unique(
        supported
            .iter()
            .map(String::as_str)
            .filter(|s| !ANTIGRAVITY_EFFORT_ORDER.contains(s)),
    );
    known
        .chain(unknown)
        .map(|k| Tier::new(k, codex_effort_label(k)))
        .collect()
}

pub fn resolve_antigravity_effort(key: Option<&str>, supported: &[String]) -> Option<Tier> {
    let key = key?;
    antigravity_efforts(supported)
        .into_iter()
        .find(|t| t.key == key)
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
    fn from_tier(tier: Tier) -> Self {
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
    pub rows: Vec<ModelRow>,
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

#[derive(Clone)]
enum ProviderData {
    Claude {
        all: Vec<ModelOption>,
        answered: bool,
        default_model: Option<String>,
        configured_visible: Vec<String>,
    },
    Codex {
        probe: Vec<CodexModel>,
        default_model: Option<String>,
        selected: Vec<String>,
    },
    Antigravity {
        probe: Vec<AntigravityModel>,
        default_model: Option<String>,
        selected: Vec<String>,
    },
    Opencode {
        names: HashMap<String, (String, String)>,
        has_availability: bool,
        has_providers: bool,
        default_model: Option<String>,
        ollama_default: Option<String>,
        selected: Vec<String>,
        filtered_selected: Vec<String>,
        ollama: Vec<String>,
    },
}

#[derive(Clone)]
pub struct ProviderCatalog {
    pub harness: Harness,
    pub rows: Vec<ModelRow>,
    pub extra_group: Option<ExtraGroup>,
    pub empty_when_installed: &'static str,
    data: ProviderData,
}

#[derive(Clone, Copy, Default)]
pub struct ProbeSnapshot<'a> {
    pub claude: &'a [ClaudeModel],
    pub claude_answered: bool,
    pub codex: &'a [CodexModel],
    pub antigravity: &'a [AntigravityModel],
    pub opencode: &'a [CatalogProvider],
}

fn claude_effort_rows(model: &ModelOption) -> Vec<EffortRow> {
    efforts_for(model)
        .into_iter()
        .map(|t| {
            let blocked = t.key == ULTRACODE && !supports_ultracode(model);
            let accent = t.key == ULTRACODE;
            EffortRow {
                hint: blocked.then(|| "needs an xhigh-capable model".into()),
                disabled: blocked.then(|| "needs an xhigh-capable model".into()),
                accent,
                ..EffortRow::from_tier(t)
            }
        })
        .collect()
}

fn claude_menu_row(m: &ModelOption) -> ModelRow {
    ModelRow {
        key: m.key.clone(),
        label: m.label.clone(),
        hint: match m.disabled {
            true => Some(
                m.description
                    .clone()
                    .unwrap_or_else(|| "unavailable".into()),
            ),
            false => m.hint.clone(),
        },
        launch_value: m.flag.clone(),
        efforts: claude_effort_rows(m),
        unlisted: m.unlisted,
        disabled: m.disabled.then(|| {
            m.description
                .clone()
                .unwrap_or_else(|| "Unavailable in this CLI version".into())
        }),
        brand: Brand::Claude,
    }
}

fn build_claude_catalog(
    live: Option<&[ClaudeModel]>,
    answered: bool,
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let all = claude_models(live);
    let visible = visible_models(
        providers.and_then(|p| p.claude.visible_models.as_deref()),
        &all,
    );
    let rows = visible.iter().map(claude_menu_row).collect();
    ProviderCatalog {
        harness: Harness::Claude,
        rows,
        extra_group: None,
        empty_when_installed: NO_MODELS,
        data: ProviderData::Claude {
            all,
            answered,
            default_model: providers.and_then(|p| p.claude.default_model.clone()),
            configured_visible: providers
                .and_then(|p| p.claude.visible_models.clone())
                .unwrap_or_default(),
        },
    }
}

fn build_codex_catalog(
    probe: &[CodexModel],
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let selected = providers.map_or(&[][..], |p| p.codex.selected_models.as_slice());
    let ids: Vec<String> = if selected.is_empty() {
        probe.iter().map(|m| m.id.clone()).collect()
    } else {
        selected.to_vec()
    };
    let rows = ids
        .iter()
        .map(|id| {
            let supported = probe
                .iter()
                .find(|m| &m.id == id)
                .map_or(&[][..], |m| m.supported_efforts.as_slice());
            ModelRow {
                key: id.clone(),
                label: id.clone(),
                hint: None,
                launch_value: Some(id.clone()),
                efforts: codex_efforts(supported)
                    .into_iter()
                    .map(EffortRow::from_tier)
                    .collect(),
                unlisted: false,
                disabled: None,
                brand: Brand::OpenAi,
            }
        })
        .collect();
    ProviderCatalog {
        harness: Harness::Codex,
        rows,
        extra_group: None,
        empty_when_installed: if selected.is_empty() {
            NONE_LISTED
        } else {
            NO_MODELS
        },
        data: ProviderData::Codex {
            probe: probe.to_vec(),
            default_model: providers.and_then(|p| p.codex.default_model.clone()),
            selected: selected.to_vec(),
        },
    }
}

fn build_antigravity_catalog(
    probe: &[AntigravityModel],
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let selected = providers.map_or(&[][..], |p| p.antigravity.selected_models.as_slice());
    let ids: Vec<String> = if selected.is_empty() {
        probe.iter().map(|m| m.id.clone()).collect()
    } else {
        selected.to_vec()
    };
    let rows = ids
        .iter()
        .map(|id| {
            let found = probe.iter().find(|m| &m.id == id);
            let label = found.map_or_else(|| id.clone(), |m| m.display_name.clone());
            let supported = found.map_or(&[][..], |m| m.supported_efforts.as_slice());
            ModelRow {
                key: id.clone(),
                label,
                hint: None,
                launch_value: Some(id.clone()),
                efforts: antigravity_efforts(supported)
                    .into_iter()
                    .map(EffortRow::from_tier)
                    .collect(),
                unlisted: false,
                disabled: None,
                brand: Brand::Antigravity,
            }
        })
        .collect();
    ProviderCatalog {
        harness: Harness::Antigravity,
        rows,
        extra_group: None,
        empty_when_installed: if selected.is_empty() {
            NONE_LISTED
        } else {
            NO_MODELS
        },
        data: ProviderData::Antigravity {
            probe: probe.to_vec(),
            default_model: providers.and_then(|p| p.antigravity.default_model.clone()),
            selected: selected.to_vec(),
        },
    }
}

fn opencode_display_label(names: &HashMap<String, (String, String)>, id: &str) -> String {
    names
        .get(id)
        .map(|(model, _)| model.clone())
        .unwrap_or_else(|| id.rsplit('/').next().unwrap_or(id).to_string())
}

fn build_opencode_catalog(
    catalog: &[CatalogProvider],
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let selected = providers.map_or(&[][..], |p| p.opencode.selected_models.as_slice());
    let ollama: Vec<String> = providers
        .map_or(&[][..], |p| p.ollama.selected_models.as_slice())
        .iter()
        .map(|id| format!("ollama/{id}"))
        .collect();
    let names: HashMap<String, (String, String)> = catalog
        .iter()
        .flat_map(|p| {
            p.models.iter().map(move |m| {
                (
                    format!("{}/{}", p.id, m.id),
                    (m.name.clone(), p.name.clone()),
                )
            })
        })
        .collect();
    let has_availability = catalog.iter().any(|p| p.available.is_some());
    let filtered_selected: Vec<String> = selected
        .iter()
        .filter(|id| !has_availability || names.contains_key(*id))
        .cloned()
        .collect();
    let rows = filtered_selected
        .iter()
        .map(|id| ModelRow {
            key: id.clone(),
            label: opencode_display_label(&names, id),
            hint: names.get(id).map(|(_, p)| p.clone()),
            launch_value: Some(id.clone()),
            efforts: Vec::new(),
            unlisted: false,
            disabled: None,
            brand: Brand::OpenCode,
        })
        .collect();
    let extra_group = (!ollama.is_empty()).then(|| ExtraGroup {
        key: "ollama",
        label: "Ollama (local)",
        brand: Brand::Ollama,
        rows: ollama
            .iter()
            .map(|id| ModelRow {
                key: id.clone(),
                label: id.trim_start_matches("ollama/").to_string(),
                hint: Some("Ollama".into()),
                launch_value: Some(id.clone()),
                efforts: Vec::new(),
                unlisted: false,
                disabled: None,
                brand: Brand::Ollama,
            })
            .collect(),
        empty: NO_MODELS,
    });
    ProviderCatalog {
        harness: Harness::Opencode,
        rows,
        extra_group,
        empty_when_installed: if selected.is_empty() {
            NONE_PICKED
        } else {
            NO_MODELS
        },
        data: ProviderData::Opencode {
            names,
            has_availability,
            has_providers: providers.is_some(),
            default_model: providers.and_then(|p| p.opencode.default_model.clone()),
            ollama_default: providers.and_then(|p| p.ollama.default_model.clone()),
            selected: selected.to_vec(),
            filtered_selected,
            ollama,
        },
    }
}

pub fn build_catalogs(
    snapshot: ProbeSnapshot<'_>,
    providers: Option<&ProviderSettings>,
) -> BTreeMap<Harness, ProviderCatalog> {
    Harness::ALL
        .into_iter()
        .map(|harness| (harness, build_catalog(harness, snapshot, providers)))
        .collect()
}

pub fn build_catalog(
    harness: Harness,
    snapshot: ProbeSnapshot<'_>,
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    match harness {
        Harness::Claude => {
            let live = (!snapshot.claude.is_empty()).then_some(snapshot.claude);
            build_claude_catalog(live, snapshot.claude_answered, providers)
        }
        Harness::Codex => build_codex_catalog(snapshot.codex, providers),
        Harness::Antigravity => build_antigravity_catalog(snapshot.antigravity, providers),
        Harness::Opencode => build_opencode_catalog(snapshot.opencode, providers),
    }
}

pub fn from_settings(harness: Harness, providers: Option<&ProviderSettings>) -> ProviderCatalog {
    build_catalog(harness, ProbeSnapshot::default(), providers)
}

pub fn launch_model(harness: Harness, key: &str) -> Option<String> {
    match harness {
        Harness::Claude => {
            let catalog = claude_models(None);
            (!key.is_empty())
                .then(|| model_option(key, &catalog).flag)
                .flatten()
        }
        Harness::Codex | Harness::Antigravity | Harness::Opencode => Some(key.to_string()),
    }
}

fn resolve_claude_model(
    prefix: &str,
    all: &[ModelOption],
    answered: bool,
    default_model: Option<&str>,
    inputs: ModelPickInputs<'_>,
) -> ResolvedModel {
    let model_key = inputs
        .pick
        .map(str::to_string)
        .or_else(|| inputs.row_model.map(|m| claude_model_key(m, all)))
        .or_else(|| inputs.agent_claude_model.map(|m| claude_model_key(m, all)))
        .or_else(|| default_model.map(str::to_string))
        .unwrap_or_default();
    let model = model_option(&model_key, all);
    let override_value = inputs.pick.map(|k| {
        model_option(k, all)
            .flag
            .unwrap_or_else(|| "default".into())
    });
    ResolvedModel {
        active_id: format!("{prefix}:{}", model.key),
        button_label: shown_model_name(&model, answered),
        launch_value: model.flag.clone(),
        override_value,
        efforts: claude_effort_rows(&model),
        key: Some(model.key),
    }
}

fn resolve_codex_model(
    prefix: &str,
    probe: &[CodexModel],
    default_model: Option<&str>,
    first_row: Option<&str>,
    inputs: ModelPickInputs<'_>,
) -> ResolvedModel {
    let id = inputs
        .pick
        .or(inputs.row_model)
        .or(inputs.agent_harness_model)
        .or(default_model)
        .or(first_row)
        .map(str::to_string);
    let supported = probe
        .iter()
        .find(|m| Some(&m.id) == id.as_ref())
        .map_or(&[][..], |m| m.supported_efforts.as_slice());
    ResolvedModel {
        button_label: id.clone().unwrap_or_else(|| "Select a model".into()),
        active_id: id
            .as_ref()
            .map_or_else(String::new, |m| format!("{prefix}:{m}")),
        launch_value: id.clone(),
        override_value: inputs.pick.map(str::to_string),
        efforts: codex_efforts(supported)
            .into_iter()
            .map(EffortRow::from_tier)
            .collect(),
        key: id,
    }
}

fn resolve_antigravity_model(
    prefix: &str,
    probe: &[AntigravityModel],
    default_model: Option<&str>,
    first_row: Option<&str>,
    inputs: ModelPickInputs<'_>,
) -> ResolvedModel {
    let id = inputs
        .pick
        .or(inputs.row_model)
        .or(inputs.agent_harness_model)
        .or_else(|| default_model.filter(|m| !m.is_empty()))
        .or(first_row)
        .map(str::to_string);
    let found = probe.iter().find(|m| Some(&m.id) == id.as_ref());
    let supported = found.map_or(&[][..], |m| m.supported_efforts.as_slice());
    let button_label = id.as_deref().map_or_else(
        || "Select a model".into(),
        |m| found.map_or_else(|| m.to_string(), |f| f.display_name.clone()),
    );
    ResolvedModel {
        button_label,
        active_id: id
            .as_ref()
            .map_or_else(String::new, |m| format!("{prefix}:{m}")),
        launch_value: id.clone(),
        override_value: inputs.pick.map(str::to_string),
        efforts: antigravity_efforts(supported)
            .into_iter()
            .map(EffortRow::from_tier)
            .collect(),
        key: id,
    }
}

struct OpencodeModelSource<'a> {
    prefix: &'a str,
    names: &'a HashMap<String, (String, String)>,
    has_availability: bool,
    has_providers: bool,
    default_model: Option<&'a str>,
    ollama_default: Option<&'a str>,
    filtered_selected: &'a [String],
    ollama: &'a [String],
}

fn resolve_opencode_model(
    src: OpencodeModelSource<'_>,
    inputs: ModelPickInputs<'_>,
) -> ResolvedModel {
    let usable = |id: &String| match id.starts_with("ollama/") {
        true => !src.has_providers || src.ollama.contains(id) || src.filtered_selected.contains(id),
        false => !src.has_availability || src.names.contains_key(id),
    };
    let row_model = inputs
        .pick
        .is_none()
        .then(|| inputs.row_model.map(str::to_string))
        .flatten();
    let id = row_model.or_else(|| {
        [
            inputs
                .pick
                .map(str::to_string)
                .filter(|id| inputs.started || usable(id)),
            inputs
                .agent_harness_model
                .map(str::to_string)
                .filter(usable),
            src.default_model.map(str::to_string).filter(usable),
            src.ollama_default.map(str::to_string),
        ]
        .into_iter()
        .flatten()
        .chain(src.filtered_selected.iter().cloned())
        .chain(src.ollama.iter().cloned())
        .find(|m| opencode_model_is_supported(m))
    });
    let button_label = id.as_deref().map_or_else(
        || "Select a model".into(),
        |m| opencode_display_label(src.names, m),
    );
    ResolvedModel {
        button_label,
        active_id: id
            .as_ref()
            .map_or_else(String::new, |m| format!("{}:{m}", src.prefix)),
        launch_value: id.clone(),
        override_value: inputs.pick.map(str::to_string),
        efforts: Vec::new(),
        key: id,
    }
}

impl ProviderCatalog {
    pub fn key_for_stored(&self, stored: &str) -> String {
        match &self.data {
            ProviderData::Claude { all, .. } => claude_model_key(stored, all),
            ProviderData::Codex { .. }
            | ProviderData::Antigravity { .. }
            | ProviderData::Opencode { .. } => stored.to_string(),
        }
    }

    pub fn resolve_model(&self, inputs: ModelPickInputs<'_>) -> ResolvedModel {
        let prefix = self.harness.as_str();
        let first_row = self.rows.first().map(|r| r.key.as_str());
        match &self.data {
            ProviderData::Claude {
                all,
                answered,
                default_model,
                ..
            } => resolve_claude_model(prefix, all, *answered, default_model.as_deref(), inputs),
            ProviderData::Codex {
                probe,
                default_model,
                ..
            } => resolve_codex_model(prefix, probe, default_model.as_deref(), first_row, inputs),
            ProviderData::Antigravity {
                probe,
                default_model,
                ..
            } => resolve_antigravity_model(
                prefix,
                probe,
                default_model.as_deref(),
                first_row,
                inputs,
            ),
            ProviderData::Opencode {
                names,
                has_availability,
                has_providers,
                default_model,
                ollama_default,
                filtered_selected,
                ollama,
                ..
            } => resolve_opencode_model(
                OpencodeModelSource {
                    prefix,
                    names,
                    has_availability: *has_availability,
                    has_providers: *has_providers,
                    default_model: default_model.as_deref(),
                    ollama_default: ollama_default.as_deref(),
                    filtered_selected,
                    ollama,
                },
                inputs,
            ),
        }
    }

    pub fn resolve_effort(&self, key: Option<&str>, model_key: Option<&str>) -> Option<Tier> {
        match &self.data {
            ProviderData::Claude { all, .. } => {
                let model = model_option(model_key.unwrap_or_default(), all);
                effective_effort(key, &model)
            }
            ProviderData::Codex { probe, .. } => {
                let supported = probe
                    .iter()
                    .find(|m| Some(m.id.as_str()) == model_key)
                    .map_or(&[][..], |m| m.supported_efforts.as_slice());
                Some(resolve_codex_effort(key, supported))
            }
            ProviderData::Antigravity { probe, .. } => {
                let supported = probe
                    .iter()
                    .find(|m| Some(m.id.as_str()) == model_key)
                    .map_or(&[][..], |m| m.supported_efforts.as_slice());
                resolve_antigravity_effort(key, supported)
            }
            ProviderData::Opencode { .. } => None,
        }
    }

    pub fn effort_for_pick_op(&self, key: &str, model_key: Option<&str>) -> Option<String> {
        match &self.data {
            ProviderData::Claude { .. } => self.resolve_effort(Some(key), model_key).map(|e| e.key),
            ProviderData::Codex { .. }
            | ProviderData::Antigravity { .. }
            | ProviderData::Opencode { .. } => Some(key.to_string()),
        }
    }

    pub fn switch_model(
        &self,
        current_key: Option<&str>,
        next_key: &str,
        raw_effort: Option<&str>,
    ) -> Option<ModelSwitch> {
        let ProviderData::Claude { all, .. } = &self.data else {
            return None;
        };
        let next = model_option(next_key, all);
        if Some(next_key) == current_key || next.disabled {
            return None;
        }
        let effort = effective_effort(raw_effort, &next).map(|e| e.key);
        Some(ModelSwitch {
            label: next.label.clone(),
            flag: resume_flag(&next),
            effort,
        })
    }

    pub fn pty_model_menu(&self, model: &str, effort: Option<&str>) -> PtyModelMenu {
        match &self.data {
            ProviderData::Codex { probe, .. } => {
                let supported = probe
                    .iter()
                    .find(|m| m.id == model)
                    .map_or(&[][..], |m| m.supported_efforts.as_slice());
                PtyModelMenu {
                    label: model.to_string(),
                    active: format!("{}:{model}", self.harness.as_str()),
                    rows: self.rows.clone(),
                    efforts: codex_efforts(supported),
                    effort_label: effort.map(|e| codex_effort_label(e).to_string()),
                }
            }
            ProviderData::Claude { all, .. } => {
                let current = all
                    .iter()
                    .find(|m| m.resolved_model.as_deref() == Some(model));
                let tiers = match current {
                    Some(m) => efforts_for(m),
                    None => EFFORTS.iter().map(|(k, l)| Tier::new(k, l)).collect(),
                };
                let rows = self
                    .rows
                    .iter()
                    .map(|r| ModelRow {
                        hint: all
                            .iter()
                            .find(|m| m.key == r.key)
                            .and_then(|m| m.hint.clone()),
                        ..r.clone()
                    })
                    .collect();
                PtyModelMenu {
                    label: model_display_name(model).unwrap_or_else(|| model.to_string()),
                    active: format!(
                        "{}:{}",
                        self.harness.as_str(),
                        current.map_or(model, |m| m.key.as_str())
                    ),
                    rows,
                    efforts: tiers.into_iter().filter(|t| t.key != ULTRACODE).collect(),
                    effort_label: effort.and_then(|e| {
                        EFFORTS
                            .iter()
                            .find(|(k, _)| *k == e)
                            .map(|(_, l)| (*l).to_string())
                    }),
                }
            }
            ProviderData::Antigravity { .. } | ProviderData::Opencode { .. } => PtyModelMenu {
                label: model.to_string(),
                active: format!("{}:{model}", self.harness.as_str()),
                rows: self.rows.clone(),
                efforts: Vec::new(),
                effort_label: None,
            },
        }
    }

    pub fn pty_pick_model(
        &self,
        key: &str,
        reported_effort: Option<&str>,
    ) -> (String, Option<String>) {
        match &self.data {
            ProviderData::Claude { all, .. } => {
                let option = all.iter().find(|m| m.key == key);
                let picked = option
                    .and_then(|m| m.resolved_model.clone().or_else(|| m.flag.clone()))
                    .unwrap_or_else(|| key.to_string());
                let effort = reported_effort
                    .filter(|e| {
                        option
                            .and_then(|m| m.efforts.as_ref())
                            .is_none_or(|efforts| efforts.iter().any(|x| x == e))
                    })
                    .map(str::to_string);
                (picked, effort)
            }
            ProviderData::Codex { .. }
            | ProviderData::Antigravity { .. }
            | ProviderData::Opencode { .. } => {
                (key.to_string(), reported_effort.map(str::to_string))
            }
        }
    }

    pub fn configured_model_choices(&self) -> Vec<String> {
        let configured: Vec<String> = match &self.data {
            ProviderData::Claude {
                configured_visible, ..
            } => configured_visible.clone(),
            ProviderData::Codex { selected, .. } | ProviderData::Antigravity { selected, .. } => {
                selected.clone()
            }
            ProviderData::Opencode {
                selected, ollama, ..
            } => selected.iter().chain(ollama.iter()).cloned().collect(),
        };
        let default = match &self.data {
            ProviderData::Claude { default_model, .. } => default_model.clone(),
            ProviderData::Codex {
                default_model,
                selected,
                ..
            }
            | ProviderData::Antigravity {
                default_model,
                selected,
                ..
            }
            | ProviderData::Opencode {
                default_model,
                selected,
                ..
            } => default_model.clone().or_else(|| selected.first().cloned()),
        }
        .filter(|m| !m.is_empty());
        unique(
            default
                .into_iter()
                .chain(configured)
                .filter(|id| !id.is_empty()),
        )
    }

    pub fn agent_model_choices(&self) -> Vec<String> {
        let trim_unique = |items: Vec<String>| {
            unique(
                items
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            )
        };
        match &self.data {
            ProviderData::Claude { .. } => Vec::new(),
            ProviderData::Codex {
                probe,
                default_model,
                selected,
            } => {
                let from_settings = trim_unique(
                    default_model
                        .iter()
                        .chain(selected.iter())
                        .cloned()
                        .collect(),
                );
                if from_settings.is_empty() {
                    trim_unique(probe.iter().map(|m| m.id.clone()).collect())
                } else {
                    from_settings
                }
            }
            ProviderData::Antigravity {
                probe,
                default_model,
                selected,
            } => {
                let from_settings = trim_unique(
                    default_model
                        .iter()
                        .chain(selected.iter())
                        .cloned()
                        .collect(),
                );
                if from_settings.is_empty() {
                    trim_unique(probe.iter().map(|m| m.id.clone()).collect())
                } else {
                    from_settings
                }
            }
            ProviderData::Opencode {
                default_model,
                selected,
                ollama,
                ..
            } => trim_unique(
                default_model
                    .iter()
                    .chain(selected.iter())
                    .chain(ollama.iter())
                    .cloned()
                    .collect(),
            ),
        }
    }
    pub fn lead_choices(
        &self,
        configured: &LeadModelSettings,
        preferred: Option<String>,
        selected: &[String],
    ) -> (Vec<(String, String)>, Vec<Tier>) {
        let value = configured.model.clone().unwrap_or_default();
        let (mut choices, tiers, fallback_label) = match &self.data {
            ProviderData::Claude { all, .. } => {
                let choices = all
                    .iter()
                    .filter(|m| !m.disabled)
                    .map(|m| (m.flag.clone().unwrap_or_default(), m.display()))
                    .collect();
                let tiers = all
                    .iter()
                    .find(|m| m.flag.as_deref().unwrap_or("") == value)
                    .map(efforts_for)
                    .unwrap_or_default();
                (choices, tiers, value.clone())
            }
            ProviderData::Codex { probe, .. } => {
                let models: Vec<_> = probe
                    .iter()
                    .map(|m| (m.id.clone(), m.id.clone(), m.supported_efforts.as_slice()))
                    .collect();
                dynamic_lead_choices(preferred, selected, configured, &models, codex_efforts)
            }
            ProviderData::Antigravity { probe, .. } => {
                let models: Vec<_> = probe
                    .iter()
                    .map(|m| {
                        (
                            m.id.clone(),
                            m.display_name.clone(),
                            m.supported_efforts.as_slice(),
                        )
                    })
                    .collect();
                dynamic_lead_choices(
                    preferred,
                    selected,
                    configured,
                    &models,
                    antigravity_efforts,
                )
            }
            ProviderData::Opencode { .. } => (Vec::new(), Vec::new(), value.clone()),
        };
        if !choices.iter().any(|(v, _)| v == &value) {
            choices.push((value, fallback_label));
        }
        (choices, tiers)
    }
}

enum ProbeSlot {
    Claude(Entity<Query<(), ClaudeProbe>>),
    Codex(Entity<Query<(), CodexProbe>>),
    Antigravity(Entity<Query<(), AntigravityProbe>>),
    Opencode(Entity<Query<(), OpencodeCatalog>>),
}

impl ProbeSlot {
    fn loaded(&self, cx: &App) -> bool {
        match self {
            Self::Claude(q) => q.read(cx).last().is_some(),
            Self::Codex(q) => q.read(cx).last().is_some(),
            Self::Antigravity(q) => q.read(cx).last().is_some(),
            Self::Opencode(q) => q.read(cx).last().is_some(),
        }
    }

    fn answered(&self, cx: &App) -> bool {
        match self {
            Self::Claude(q) => {
                let r = q.read(cx);
                r.last().is_some() || r.error().is_some()
            }
            Self::Codex(q) => {
                let r = q.read(cx);
                r.last().is_some() || r.error().is_some()
            }
            Self::Antigravity(q) => {
                let r = q.read(cx);
                r.last().is_some() || r.error().is_some()
            }
            Self::Opencode(q) => {
                let r = q.read(cx);
                r.last().is_some() || r.error().is_some()
            }
        }
    }
}

#[derive(Default)]
pub struct CatalogProbes {
    slots: BTreeMap<Harness, ProbeSlot>,
}

fn dynamic_model_choices(
    preferred: Option<String>,
    selected: &[String],
    models: &[(String, String)],
) -> Vec<(String, String)> {
    let display = |id: &str| {
        models
            .iter()
            .find(|(m, _)| m == id)
            .map_or_else(|| id.to_string(), |(_, name)| name.clone())
    };
    let default = preferred.map_or_else(
        || "Default".to_string(),
        |id| format!("Default ({})", display(&id)),
    );
    let ids: Vec<&String> = match selected.is_empty() {
        true => models.iter().map(|(id, _)| id).collect(),
        false => selected.iter().collect(),
    };
    std::iter::once((String::new(), default))
        .chain(ids.into_iter().map(|id| (id.clone(), display(id))))
        .collect()
}

fn dynamic_lead_choices(
    preferred: Option<String>,
    selected: &[String],
    configured: &LeadModelSettings,
    models: &[(String, String, &[String])],
    efforts: fn(&[String]) -> Vec<Tier>,
) -> (Vec<(String, String)>, Vec<Tier>, String) {
    let value = configured.model.clone().unwrap_or_default();
    let chosen = configured.model.clone().or_else(|| preferred.clone());
    let supported = models
        .iter()
        .find(|(id, _, _)| Some(id) == chosen.as_ref())
        .map_or(&[][..], |(_, _, e)| *e);
    let pairs: Vec<(String, String)> = models
        .iter()
        .map(|(id, name, _)| (id.clone(), name.clone()))
        .collect();
    let choices = dynamic_model_choices(preferred, selected, &pairs);
    let fallback = models
        .iter()
        .find(|(id, _, _)| id == &value)
        .map_or(value, |(_, name, _)| name.clone());
    (choices, efforts(supported), fallback)
}

fn binary_ok(harness: Harness, binaries: &[BinaryStatus]) -> bool {
    let kind = hyprlayer_core::agent::binary_kind(harness);
    binaries
        .iter()
        .any(|b| b.kind == kind && matches!(b.state, BinaryState::Ok))
}

fn open_probe<T: 'static>(
    harness: Harness,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<T>,
) -> ProbeSlot {
    match harness {
        Harness::Claude => ProbeSlot::Claude(claude_probe(connection, io, cx)),
        Harness::Codex => ProbeSlot::Codex(codex_probe(connection, io, cx)),
        Harness::Antigravity => ProbeSlot::Antigravity(antigravity_probe(connection, io, cx)),
        Harness::Opencode => ProbeSlot::Opencode(opencode_catalog(connection, io, cx)),
    }
}

impl CatalogProbes {
    pub fn for_lead<T: 'static>(
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) -> Self {
        Self {
            slots: BTreeMap::from([(
                Harness::Claude,
                open_probe(Harness::Claude, connection, io, cx),
            )]),
        }
    }

    pub fn for_agents<T: 'static>(services: &Services, cx: &mut Context<T>) -> Self {
        let claude = services.claude_probe(cx);
        let codex = services.codex_probe(cx);
        // server-compat: gated on antigravity_harness
        let antigravity = services.antigravity_probe(cx);
        cx.observe(&claude, |_, _, cx| cx.notify()).detach();
        cx.observe(&codex, |_, _, cx| cx.notify()).detach();
        cx.observe(&antigravity, |_, _, cx| cx.notify()).detach();
        Self {
            slots: BTreeMap::from([
                (Harness::Claude, ProbeSlot::Claude(claude)),
                (Harness::Codex, ProbeSlot::Codex(codex)),
                (Harness::Antigravity, ProbeSlot::Antigravity(antigravity)),
            ]),
        }
    }

    pub fn ensure<T: 'static>(
        &mut self,
        harness: Harness,
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) {
        if self.slots.contains_key(&harness) || !harness.supports_lead() {
            return;
        }
        let supported = connection
            .read(cx)
            .server_features()
            .is_some_and(|f| f.supports_harness(harness.as_str()));
        if supported || !harness.requires_compat_engine_field() {
            self.slots
                .insert(harness, open_probe(harness, connection, io, cx));
        }
    }

    pub fn ensure_for_chat<T: 'static>(
        &mut self,
        providers: Option<&ProviderSettings>,
        binaries: &[BinaryStatus],
        features: &Features,
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) {
        for harness in Harness::ALL {
            if self.slots.contains_key(&harness) {
                continue;
            }
            let want = match harness {
                Harness::Claude => true,
                Harness::Codex => binary_ok(harness, binaries),
                Harness::Antigravity => {
                    features.supports_harness(harness.as_str()) && binary_ok(harness, binaries)
                }
                Harness::Opencode => {
                    providers.is_some_and(|p| !p.opencode.selected_models.is_empty())
                }
            };
            if want {
                self.slots
                    .insert(harness, open_probe(harness, connection, io, cx));
            }
        }
    }

    pub fn ensure_for_pty<T: 'static>(
        &mut self,
        harness: Option<Harness>,
        connection: &Entity<Connection>,
        io: &Io,
        cx: &mut Context<T>,
    ) {
        let Some(harness) = harness else {
            return;
        };
        if !self.slots.contains_key(&harness) && matches!(harness, Harness::Claude | Harness::Codex)
        {
            self.slots
                .insert(harness, open_probe(harness, connection, io, cx));
        }
    }

    pub fn started(&self, harness: Harness) -> bool {
        self.slots.contains_key(&harness)
    }

    pub fn loaded(&self, harness: Harness, cx: &App) -> bool {
        self.slots.get(&harness).is_some_and(|s| s.loaded(cx))
    }

    pub fn claude_probe_models<'a>(&self, cx: &'a App) -> Option<&'a [ClaudeModel]> {
        match self.slots.get(&Harness::Claude) {
            Some(ProbeSlot::Claude(q)) => q.read(cx).last().map(|p| p.models.as_slice()),
            _ => None,
        }
    }

    pub fn snapshot(
        &self,
        providers: Option<&ProviderSettings>,
        cx: &App,
    ) -> BTreeMap<Harness, ProviderCatalog> {
        let snap = self.probe_snapshot(cx);
        build_catalogs(snap, providers)
    }

    pub fn catalog(
        &self,
        harness: Harness,
        providers: Option<&ProviderSettings>,
        cx: &App,
    ) -> ProviderCatalog {
        let snap = self.probe_snapshot(cx);
        build_catalog(harness, snap, providers)
    }

    fn probe_snapshot<'a>(&self, cx: &'a App) -> ProbeSnapshot<'a> {
        let claude = self.claude_probe_models(cx).unwrap_or(&[]);
        let claude_answered = self
            .slots
            .get(&Harness::Claude)
            .is_some_and(|s| s.answered(cx));
        let codex = match self.slots.get(&Harness::Codex) {
            Some(ProbeSlot::Codex(q)) => q.read(cx).last().map_or(&[][..], |p| p.models.as_slice()),
            _ => &[],
        };
        let antigravity = match self.slots.get(&Harness::Antigravity) {
            Some(ProbeSlot::Antigravity(q)) => {
                q.read(cx).last().map_or(&[][..], |p| p.models.as_slice())
            }
            _ => &[],
        };
        let opencode = match self.slots.get(&Harness::Opencode) {
            Some(ProbeSlot::Opencode(q)) => q
                .read(cx)
                .last()
                .map_or(&[][..], |c| c.providers.as_slice()),
            _ => &[],
        };
        ProbeSnapshot {
            claude,
            claude_answered,
            codex,
            antigravity,
            opencode,
        }
    }

    pub fn lead_choices(
        &self,
        harness: Harness,
        configured: &LeadModelSettings,
        providers: &ProviderSettings,
        cx: &App,
    ) -> (Vec<(String, String)>, Vec<Tier>) {
        let saved = providers.saved(harness, hyprlayer_core::settings::OpencodeDefault::OwnOnly);
        self.catalog(harness, Some(providers), cx).lead_choices(
            configured,
            saved.preferred_model(),
            saved.selected,
        )
    }

    pub fn loaded_dump(&self, cx: &App) -> Vec<(String, bool)> {
        std::iter::once(("modelsLoaded".to_string(), self.loaded(Harness::Claude, cx)))
            .chain(
                Harness::lead_harnesses()
                    .filter(|h| hyprlayer_core::agent::lead_support(*h).has_dynamic_models)
                    .map(|h| (format!("{}Loaded", h.as_str()), self.loaded(h, cx))),
            )
            .collect()
    }
}
