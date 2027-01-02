use std::collections::HashMap;

use hyprlayer_core::Harness;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::opencode::catalog::OpencodeCatalog;
use hyprlayer_core::settings::{AppSettings, TabTitleSettings};
use hyprlayer_proto::Features;

use super::ui::Choice;
use crate::catalog::{claude_models, unique};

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

fn default_title_model_id(harness: Harness) -> &'static str {
    harness
        .title_model()
        .strip_prefix(harness.as_str())
        .and_then(|rest| rest.strip_prefix(':'))
        .unwrap_or_else(|| harness.title_model())
}

fn unique_prefixed<'a>(
    harness: Harness,
    ids: impl IntoIterator<Item = &'a str>,
) -> Vec<(String, String)> {
    let prefix = harness.as_str();
    unique(ids)
        .into_iter()
        .map(|id| (format!("{prefix}:{id}"), id.to_string()))
        .collect()
}

fn assemble_choices(
    groups: [(Harness, Vec<(String, String)>); 4],
    resolved: &str,
    pinned: Option<&str>,
) -> Vec<Choice> {
    let listed = groups
        .iter()
        .flat_map(|(_, options)| options)
        .any(|(value, _)| pinned == Some(value.as_str()));
    let catalogs = groups.into_iter().flat_map(|(harness, options)| {
        let group = harness.display_name();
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

pub(super) fn title_model_choices(
    probe: Option<&ClaudeProbe>,
    catalog: Option<&OpencodeCatalog>,
    settings: &AppSettings,
    pinned: Option<&str>,
    features: &Features,
) -> Vec<Choice> {
    let claude: Vec<(String, String)> = claude_models(probe.map(|p| p.models.as_slice()))
        .into_iter()
        .filter(|m| !m.disabled)
        .map(|m| {
            let value = format!("claude:{}", m.flag.as_deref().unwrap_or(""));
            (value, m.display())
        })
        .collect();

    let codex = unique_prefixed(
        Harness::Codex,
        std::iter::once(default_title_model_id(Harness::Codex)).chain(
            settings
                .providers
                .codex
                .selected_models
                .iter()
                .map(String::as_str),
        ),
    );

    let antigravity = if features.supports_harness(Harness::Antigravity.as_str()) {
        unique_prefixed(
            Harness::Antigravity,
            std::iter::once(default_title_model_id(Harness::Antigravity))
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
                ),
        )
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
        .map(|h| features.or_claude(h));
    let resolved = TabTitleSettings::default_model_for(effective_harness);
    assemble_choices(
        [
            (Harness::Claude, claude),
            (Harness::Codex, codex),
            (Harness::Antigravity, antigravity),
            (Harness::Opencode, opencode),
        ],
        resolved,
        pinned,
    )
}
