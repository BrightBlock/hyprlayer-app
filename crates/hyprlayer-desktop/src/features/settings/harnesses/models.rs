//! What only the harness tabs need on top of `crate::catalog`: the list's names and the selects'
//! choices.

use super::super::ui::Choice;
use crate::catalog::{self, EFFORTS, ModelOption};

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
    catalog::codex_efforts(supported)
        .into_iter()
        .map(|t| Choice::new(t.key, t.label))
        .collect()
}

pub fn antigravity_efforts(supported: &[String]) -> Vec<Choice> {
    catalog::antigravity_efforts(supported)
        .into_iter()
        .map(|t| Choice::new(t.key, t.label))
        .collect()
}
