//! What only the harness tabs need on top of `settings::models`' Claude catalog: the visible-model
//! keys (`lib/domain/models.ts`), the effort choices and Codex's effort labels.

use super::super::models::{claude_models, ModelOption};
use super::super::ui::Choice;

pub const DEFAULT_EFFORT_KEY: &str = "high";

const EFFORTS: [(&str, &str); 6] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
    ("ultracode", "Ultracode"),
];

/// `MODELS`: with no live list the catalog is exactly the presets and legacy models.
fn presets() -> Vec<ModelOption> {
    claude_models(None)
}

/// The list's and the picker's name: `Opus 5 1M`.
pub fn name(m: &ModelOption) -> String {
    match &m.hint {
        Some(h) => format!("{} {h}", m.label),
        None => m.label.clone(),
    }
}

pub fn detail(m: &ModelOption) -> String {
    m.flag.clone().unwrap_or_else(|| m.key.clone())
}

/// `modelOption`: the catalog's entry, a preset's, or the key standing for itself.
pub fn model_option(key: &str, catalog: &[ModelOption]) -> ModelOption {
    catalog
        .iter()
        .find(|m| m.key == key)
        .cloned()
        .or_else(|| presets().into_iter().find(|m| m.key == key))
        .unwrap_or_else(|| ModelOption {
            key: key.into(),
            label: key.into(),
            hint: None,
            flag: Some(key.into()),
            efforts: Vec::new(),
            unlisted: false,
            disabled: false,
        })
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
    unique(catalog.iter().chain(&presets()).map(|m| m.key.clone()))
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

pub fn model_choices(catalog: &[ModelOption]) -> Vec<Choice> {
    catalog
        .iter()
        .map(|m| Choice {
            disabled: m.disabled,
            ..Choice::new(m.key.clone(), m.display())
        })
        .collect()
}

pub fn effort_choices() -> Vec<Choice> {
    EFFORTS.iter().map(|(k, l)| Choice::new(*k, *l)).collect()
}

/// `codexEfforts`: the efforts the models offer, else Codex's four.
pub fn codex_efforts(supported: &[String]) -> Vec<Choice> {
    let label = |k: &str| {
        match k {
            "minimal" => "Minimal",
            "low" => "Low",
            "medium" => "Medium",
            "high" => "High",
            "xhigh" => "Extra high",
            "max" => "Max",
            "ultra" => "Ultra",
            other => other,
        }
        .to_string()
    };
    if supported.is_empty() {
        ["low", "medium", "high", "xhigh"]
            .iter()
            .map(|k| Choice::new(*k, label(k)))
            .collect()
    } else {
        supported
            .iter()
            .map(|k| Choice::new(k.clone(), label(k)))
            .collect()
    }
}
