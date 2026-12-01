//! Model catalogs for the settings selects: Claude's (`lib/domain/models.ts`) and the title and
//! evaluator model choices (`titleModel.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::claude::{ClaudeModel, ClaudeProbe};
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::{AppSettings, TabTitleSettings, DEFAULT_CODEX_TAB_TITLE_MODEL};

use super::ui::Choice;
use super::Ctx;
use crate::events::Topic;
use crate::query::{fetch, Query};

/// `claude_probe`, refreshed when the binaries change; the caller re-renders on each read.
pub(super) fn claude_probe<T: 'static>(
    ctx: &Ctx,
    cx: &mut Context<T>,
) -> Entity<Query<(), ClaudeProbe>> {
    let query = cx.new(|cx| {
        Query::new(
            (),
            &[Topic::Binaries],
            fetch(|c: Arc<RpcClient>, ()| async move { c.claude_probe().await }),
            ctx.connection.clone(),
            ctx.io.clone(),
            cx,
        )
    });
    cx.observe(&query, |_, _, cx| cx.notify()).detach();
    query
}

/// `opencode_catalog(false)`: the cached catalog, never a forced refetch.
pub(super) fn opencode_catalog<T: 'static>(
    ctx: &Ctx,
    cx: &mut Context<T>,
) -> Entity<Query<(), OpencodeCatalog>> {
    let query = cx.new(|cx| {
        Query::new(
            (),
            &[],
            fetch(|c: Arc<RpcClient>, ()| async move { c.opencode_catalog(false).await }),
            ctx.connection.clone(),
            ctx.io.clone(),
            cx,
        )
    });
    cx.observe(&query, |_, _, cx| cx.notify()).detach();
    query
}

#[derive(Clone, Debug)]
pub(super) struct ModelOption {
    pub key: String,
    pub label: String,
    pub hint: Option<String>,
    pub flag: Option<String>,
    pub efforts: Vec<String>,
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

pub(super) const DEFAULT_MODEL_KEY: &str = "opus";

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
        efforts: Vec::new(),
        unlisted: false,
        disabled: false,
    }
}

/// `claude-opus-4-8-20260101[1m]` → `Opus 4.8`; `None` for an id that isn't family-version.
fn model_display_name(resolved: &str) -> Option<String> {
    let bare = strip_bracket(resolved);
    let bare = strip_date(bare.strip_prefix("claude-").unwrap_or(bare));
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

/// A trailing `[...]`.
fn strip_bracket(id: &str) -> &str {
    match (id.strip_suffix(']'), id.rfind('[')) {
        (Some(inner), Some(open)) if !inner[open + 1..].contains(']') => &id[..open],
        _ => id,
    }
}

/// A trailing `-YYYYMMDD`, optionally followed by `-vN`.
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
                efforts: m.supported_effort_levels.clone(),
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
pub(super) fn claude_models(live: Option<&[ClaudeModel]>) -> Vec<ModelOption> {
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

/// The select value for "no pin": core then follows the default harness.
pub(super) const FOLLOW_HARNESS: &str = "";

pub(super) fn title_model_value(model: Option<&str>) -> &str {
    model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(FOLLOW_HARNESS)
}

pub(super) fn title_model_from_value(value: &str) -> Option<String> {
    (value != FOLLOW_HARNESS).then(|| value.to_string())
}

/// `titleModelGroups`: Follow first, then each catalog with the followed model marked; a pin no
/// catalog lists keeps a group of its own.
pub(super) fn title_model_choices(
    probe: Option<&ClaudeProbe>,
    catalog: Option<&OpencodeCatalog>,
    settings: &AppSettings,
    pinned: Option<&str>,
) -> Vec<Choice> {
    let claude: Vec<(String, String)> = claude_models(probe.map(|p| p.models.as_slice()))
        .into_iter()
        .filter(|m| !m.disabled)
        .map(|m| {
            let value = format!("claude:{}", m.flag.as_deref().unwrap_or(""));
            (value, m.display())
        })
        .collect();

    let codex_default = DEFAULT_CODEX_TAB_TITLE_MODEL.trim_start_matches("codex:");
    let mut seen = HashSet::new();
    let codex: Vec<(String, String)> = std::iter::once(codex_default)
        .chain(
            settings
                .providers
                .codex
                .selected_models
                .iter()
                .map(String::as_str),
        )
        .filter(|id| seen.insert(*id))
        .map(|id| (format!("codex:{id}"), id.to_string()))
        .collect();

    let names: HashMap<String, &str> = catalog
        .into_iter()
        .flat_map(|c| &c.providers)
        .flat_map(|p| {
            p.models
                .iter()
                .map(move |m| (format!("{}/{}", p.id, m.id), m.name.as_str()))
        })
        .collect();
    let opencode: Vec<(String, String)> = settings
        .providers
        .opencode
        .selected_models
        .iter()
        .map(|id| {
            let label = names.get(id).copied().unwrap_or(id);
            (format!("opencode:{id}"), label.to_string())
        })
        .collect();

    let resolved =
        TabTitleSettings::default_model_for(settings.providers.default_harness.as_deref());
    let groups = [("Claude", claude), ("Codex", codex), ("OpenCode", opencode)];
    let listed = groups
        .iter()
        .flat_map(|(_, options)| options)
        .any(|(value, _)| pinned == Some(value.as_str()));
    let catalogs = groups.into_iter().flat_map(|(group, options)| {
        options
            .into_iter()
            .enumerate()
            .map(move |(i, (value, label))| {
                let label = if value == resolved {
                    format!("{label} (default)")
                } else {
                    label
                };
                let choice = Choice::new(value, label);
                if i == 0 {
                    choice.group(group)
                } else {
                    choice
                }
            })
    });
    let pin = pinned
        .filter(|p| !p.trim().is_empty() && !listed)
        .map(|pin| Choice::new(pin, pin).group("Pinned"));
    std::iter::once(Choice::new(FOLLOW_HARNESS, "Follow harness"))
        .chain(catalogs)
        .chain(pin)
        .collect()
}
