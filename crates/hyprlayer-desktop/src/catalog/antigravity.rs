use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::Harness;
use hyprlayer_core::antigravity::{AntigravityModel, AntigravityProbe};
use hyprlayer_core::settings::{LeadModelSettings, ProviderSettings};
use hyprlayer_ui::brand::Brand;

use super::{
    DynamicModel, ModelPickInputs, ModelRow, ModelSource, ProviderCatalog, ResolvedModel, Tier,
    dynamic_agent_choices, dynamic_configured_choices, dynamic_lead_choices, dynamic_rows,
    effort_label, resolve_dynamic_model, unique,
};
use crate::query::sign_in_stale;

const ANTIGRAVITY_EFFORT_ORDER: [&str; 7] =
    ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

pub(super) fn antigravity_stale(probe: &AntigravityProbe) -> Duration {
    sign_in_stale(probe.signed_in)
}

pub(super) fn antigravity_efforts(supported: &[String]) -> Vec<Tier> {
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
        .map(|k| Tier::new(k, effort_label(k)))
        .collect()
}

fn resolve_antigravity_effort(key: Option<&str>, supported: &[String]) -> Option<Tier> {
    let key = key?;
    antigravity_efforts(supported)
        .into_iter()
        .find(|t| t.key == key)
}

impl DynamicModel for AntigravityModel {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn supported_efforts(&self) -> &[String] {
        &self.supported_efforts
    }
}

struct AntigravitySource {
    probe: Arc<Vec<AntigravityModel>>,
    default_model: Option<String>,
    selected: Vec<String>,
}

impl ModelSource for AntigravitySource {
    fn resolve_model(&self, rows: &[ModelRow], inputs: ModelPickInputs<'_>) -> ResolvedModel {
        resolve_dynamic_model(
            Harness::Antigravity,
            &self.probe,
            self.default_model.as_deref(),
            true,
            rows.first().map(|r| r.key.as_str()),
            inputs,
            antigravity_efforts,
        )
    }

    fn resolve_effort(&self, key: Option<&str>, model_key: Option<&str>) -> Option<Tier> {
        let supported = self
            .probe
            .iter()
            .find(|m| Some(m.id.as_str()) == model_key)
            .map_or(&[][..], |m| m.supported_efforts.as_slice());
        resolve_antigravity_effort(key, supported)
    }

    fn configured_model_choices(&self) -> Vec<String> {
        dynamic_configured_choices(self.default_model.as_deref(), &self.selected)
    }

    fn agent_model_choices(&self) -> Vec<String> {
        dynamic_agent_choices(&self.probe, self.default_model.as_deref(), &self.selected)
    }

    fn lead_choices(
        &self,
        configured: &LeadModelSettings,
        preferred: Option<String>,
        selected: &[String],
    ) -> (Vec<(String, String)>, Vec<Tier>) {
        dynamic_lead_choices(
            &self.probe,
            preferred,
            selected,
            configured,
            antigravity_efforts,
        )
    }
}

pub(super) fn build(
    cached: Option<Arc<Vec<AntigravityModel>>>,
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let probe = cached.unwrap_or_default();
    let selected = providers.map_or(&[][..], |p| p.antigravity.selected_models.as_slice());
    let (rows, empty) = dynamic_rows(&probe, selected, Brand::Antigravity, antigravity_efforts);
    ProviderCatalog::new(
        Harness::Antigravity,
        rows,
        None,
        empty,
        Arc::new(AntigravitySource {
            probe,
            default_model: providers.and_then(|p| p.antigravity.default_model.clone()),
            selected: selected.to_vec(),
        }),
    )
}
