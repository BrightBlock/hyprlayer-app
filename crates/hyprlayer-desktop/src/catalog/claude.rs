use std::collections::HashSet;
use std::sync::Arc;

use hyprlayer_core::Harness;
use hyprlayer_core::claude::ClaudeModel;
use hyprlayer_core::settings::{LeadModelSettings, ProviderSettings};
use hyprlayer_ui::brand::Brand;

use super::{
    DEFAULT_EFFORT_KEY, DEFAULT_MODEL_KEY, EFFORTS, EffortRow, ModelOption, ModelPickInputs,
    ModelRow, ModelSource, ModelSwitch, ProviderCatalog, PtyModelMenu, ResolvedModel, Tier,
    ULTRACODE, unique,
};
use crate::status_controls::NO_MODELS;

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

pub(super) fn model_display_name(resolved: &str) -> Option<String> {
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

fn strip_disabled(name: &str) -> &str {
    const SUFFIX: &str = "(disabled)";
    match name.len().checked_sub(SUFFIX.len()) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(SUFFIX) => {
            name[..at].trim_end()
        }
        _ => name,
    }
}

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

pub(super) fn model_option(key: &str, catalog: &[ModelOption]) -> ModelOption {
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

fn shown_model_name(model: &ModelOption, listed: bool) -> String {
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

fn resume_flag(model: &ModelOption) -> String {
    model
        .flag
        .clone()
        .or_else(|| model.resolved_model.clone())
        .unwrap_or_else(|| "claude-opus-5".into())
}

fn claude_model_key(flag_or_id: &str, catalog: &[ModelOption]) -> String {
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

pub(super) fn known_model_keys(catalog: &[ModelOption]) -> Vec<String> {
    unique(
        catalog
            .iter()
            .map(|m| m.key.clone())
            .chain(presets().map(|p| p.0.to_string())),
    )
}

pub(super) fn normalize_visible_model_keys(
    keys: &[String],
    catalog: &[ModelOption],
) -> Vec<String> {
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

fn visible_models(keys: Option<&[String]>, catalog: &[ModelOption]) -> Vec<ModelOption> {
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

fn supports_ultracode(model: &ModelOption) -> bool {
    match &model.efforts {
        Some(efforts) => efforts.iter().any(|e| e == "xhigh"),
        None => ULTRACODE_MODEL_KEYS.contains(&model.key.as_str()),
    }
}

fn efforts_for(model: &ModelOption) -> Vec<Tier> {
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

fn effective_effort(key: Option<&str>, model: &ModelOption) -> Option<Tier> {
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

struct ClaudeSource {
    all: Arc<Vec<ModelOption>>,
    answered: bool,
    default_model: Option<String>,
    configured_visible: Vec<String>,
}

impl ModelSource for ClaudeSource {
    fn key_for_stored(&self, stored: &str) -> String {
        claude_model_key(stored, &self.all)
    }

    fn resolve_model(&self, _rows: &[ModelRow], inputs: ModelPickInputs<'_>) -> ResolvedModel {
        let model_key = inputs
            .pick
            .map(str::to_string)
            .or_else(|| inputs.row_model.map(|m| claude_model_key(m, &self.all)))
            .or_else(|| {
                inputs
                    .agent_claude_model
                    .map(|m| claude_model_key(m, &self.all))
            })
            .or_else(|| self.default_model.clone())
            .unwrap_or_default();
        let model = model_option(&model_key, &self.all);
        let override_value = inputs.pick.map(|k| {
            model_option(k, &self.all)
                .flag
                .unwrap_or_else(|| "default".into())
        });
        // WHY: the live catalog labels its default model "Default", so show the model it resolves to.
        let button_label = shown_model_name(&model, self.answered);
        ResolvedModel {
            active_id: format!("{}:{}", Harness::Claude.as_str(), model.key),
            button_label,
            launch_value: model.flag.clone(),
            override_value,
            efforts: claude_effort_rows(&model),
            key: Some(model.key),
        }
    }

    fn resolve_effort(&self, key: Option<&str>, model_key: Option<&str>) -> Option<Tier> {
        let model = model_option(model_key.unwrap_or_default(), &self.all);
        effective_effort(key, &model)
    }

    fn effort_for_pick_op(&self, key: &str, model_key: Option<&str>) -> Option<String> {
        self.resolve_effort(Some(key), model_key).map(|e| e.key)
    }

    fn switch_model(
        &self,
        current_key: Option<&str>,
        next_key: &str,
        raw_effort: Option<&str>,
    ) -> Option<ModelSwitch> {
        let next = model_option(next_key, &self.all);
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

    fn pty_model_menu(
        &self,
        harness: Harness,
        rows: &[ModelRow],
        model: &str,
        effort: Option<&str>,
    ) -> PtyModelMenu {
        let current = self
            .all
            .iter()
            .find(|m| m.resolved_model.as_deref() == Some(model));
        let tiers = match current {
            Some(m) => efforts_for(m),
            None => EFFORTS.iter().map(|(k, l)| Tier::new(k, l)).collect(),
        };
        let pty_rows = rows
            .iter()
            .map(|r| ModelRow {
                hint: self
                    .all
                    .iter()
                    .find(|m| m.key == r.key)
                    .and_then(|m| m.hint.clone()),
                ..r.clone()
            })
            .collect();
        // WHY: Ultracode is a Tab toggle in claude's /effort, which the driver never presses.
        let efforts = tiers.into_iter().filter(|t| t.key != ULTRACODE).collect();
        PtyModelMenu {
            label: model_display_name(model).unwrap_or_else(|| model.to_string()),
            active: format!(
                "{}:{}",
                harness.as_str(),
                current.map_or(model, |m| m.key.as_str())
            ),
            rows: pty_rows,
            efforts,
            effort_label: effort.and_then(|e| {
                EFFORTS
                    .iter()
                    .find(|(k, _)| *k == e)
                    .map(|(_, l)| (*l).to_string())
            }),
        }
    }

    fn pty_pick_model(&self, key: &str, reported_effort: Option<&str>) -> (String, Option<String>) {
        // WHY: claude's picker matches the model's name, so send the id it resolves to.
        let option = self.all.iter().find(|m| m.key == key);
        let picked = option
            .and_then(|m| m.resolved_model.clone().or_else(|| m.flag.clone()))
            .unwrap_or_else(|| key.to_string());
        // WHY: read before the switch because claude moves effort to the new model's own when it switches.
        let effort = reported_effort
            .filter(|e| {
                option
                    .and_then(|m| m.efforts.as_ref())
                    .is_none_or(|efforts| efforts.iter().any(|x| x == e))
            })
            .map(str::to_string);
        (picked, effort)
    }

    fn configured_model_choices(&self) -> Vec<String> {
        let default = self.default_model.clone().filter(|m| !m.is_empty());
        unique(
            default
                .into_iter()
                .chain(self.configured_visible.iter().cloned())
                .filter(|id| !id.is_empty()),
        )
    }

    fn lead_choices(
        &self,
        configured: &LeadModelSettings,
        _preferred: Option<String>,
        _selected: &[String],
    ) -> (Vec<(String, String)>, Vec<Tier>) {
        let value = configured.model.clone().unwrap_or_default();
        let base: Vec<(String, String)> = self
            .all
            .iter()
            .filter(|m| !m.disabled)
            .map(|m| (m.flag.clone().unwrap_or_default(), m.display()))
            .collect();
        let tiers = self
            .all
            .iter()
            .find(|m| m.flag.as_deref().unwrap_or("") == value)
            .map(efforts_for)
            .unwrap_or_default();
        let fallback = (!base.iter().any(|(v, _)| v == &value)).then(|| (value.clone(), value));
        (base.into_iter().chain(fallback).collect(), tiers)
    }
}

pub(super) fn build(
    cached: Option<Arc<Vec<ModelOption>>>,
    answered: bool,
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let all = cached.unwrap_or_else(|| Arc::new(claude_models(None)));
    let visible = visible_models(
        providers.and_then(|p| p.claude.visible_models.as_deref()),
        &all,
    );
    let rows: Arc<[ModelRow]> = Arc::from(visible.iter().map(claude_menu_row).collect::<Vec<_>>());
    ProviderCatalog::new(
        Harness::Claude,
        rows,
        None,
        NO_MODELS,
        Arc::new(ClaudeSource {
            all,
            answered,
            default_model: providers.and_then(|p| p.claude.default_model.clone()),
            configured_visible: providers
                .and_then(|p| p.claude.visible_models.clone())
                .unwrap_or_default(),
        }),
    )
}
