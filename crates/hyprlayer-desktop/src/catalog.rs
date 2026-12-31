//! The harnesses' model catalogs (`lib/domain/models.ts`) and the reads that fill them, for
//! Settings and the status bar's session controls.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui::{AppContext as _, Context, Entity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::antigravity::AntigravityProbe;
use hyprlayer_core::claude::{ClaudeModel, ClaudeProbe};
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;

use crate::connection::Connection;
use crate::events::Topic;
use crate::io::Io;
use crate::query::{Fetch, Query, fetch, sign_in_stale};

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
