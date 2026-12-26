//! The title and evaluator model choices (`titleModel.ts`) over `crate::catalog`.

use std::collections::{HashMap, HashSet};

use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::{
    AppSettings, DEFAULT_ANTIGRAVITY_TAB_TITLE_MODEL, DEFAULT_CODEX_TAB_TITLE_MODEL,
    TabTitleSettings,
};

use super::ui::Choice;
use crate::catalog::claude_models;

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
    antigravity_supported: bool,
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

    let antigravity: Vec<(String, String)> = if antigravity_supported {
        let antigravity_default =
            DEFAULT_ANTIGRAVITY_TAB_TITLE_MODEL.trim_start_matches("antigravity:");
        let mut seen = HashSet::new();
        std::iter::once(antigravity_default)
            .chain(
                settings
                    .providers
                    .antigravity
                    .default_model
                    .as_deref()
                    .filter(|m| !m.is_empty()),
            )
            .chain(
                settings
                    .providers
                    .antigravity
                    .selected_models
                    .iter()
                    .map(String::as_str)
                    .filter(|m| !m.is_empty()),
            )
            .filter(|id| seen.insert(*id))
            .map(|id| (format!("antigravity:{id}"), id.to_string()))
            .collect()
    } else {
        Vec::new()
    };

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

    let effective_harness = settings
        .providers
        .default_harness
        .as_deref()
        .filter(|h| antigravity_supported || *h != "antigravity");
    let resolved = TabTitleSettings::default_model_for(effective_harness);
    let groups = [
        ("Claude", claude),
        ("Codex", codex),
        ("Antigravity", antigravity),
        ("OpenCode", opencode),
    ];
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
                if i == 0 { choice.group(group) } else { choice }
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
