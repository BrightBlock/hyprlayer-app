use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::Harness;
use hyprlayer_core::codex::{CodexModel, CodexProbe};
use hyprlayer_core::settings::{LeadModelSettings, ProviderSettings};
use hyprlayer_ui::brand::Brand;

use super::{
    DynamicModel, ModelPickInputs, ModelRow, ModelSource, ProviderCatalog, PtyModelMenu,
    ResolvedModel, Tier, dynamic_agent_choices, dynamic_configured_choices, dynamic_lead_choices,
    dynamic_rows, effort_label, resolve_dynamic_model,
};
use crate::query::sign_in_stale;

const DEFAULT_CODEX_EFFORT_KEY: &str = "medium";

pub(super) fn codex_stale(probe: &CodexProbe) -> Duration {
    sign_in_stale(probe.auth.method.is_some())
}

pub(super) fn codex_efforts(supported: &[String]) -> Vec<Tier> {
    let keys: Vec<&str> = if supported.is_empty() {
        vec!["low", "medium", "high", "xhigh"]
    } else {
        supported.iter().map(String::as_str).collect()
    };
    keys.into_iter()
        .map(|k| Tier::new(k, effort_label(k)))
        .collect()
}

fn resolve_codex_effort(key: Option<&str>, supported: &[String]) -> Tier {
    let options = codex_efforts(supported);
    let find = |k: &str| options.iter().find(|e| e.key == k).cloned();
    key.and_then(find)
        .or_else(|| find(DEFAULT_CODEX_EFFORT_KEY))
        .unwrap_or_else(|| options[0].clone())
}

impl DynamicModel for CodexModel {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.id
    }

    fn supported_efforts(&self) -> &[String] {
        &self.supported_efforts
    }
}

struct CodexSource {
    probe: Arc<Vec<CodexModel>>,
    default_model: Option<String>,
    selected: Vec<String>,
}

impl ModelSource for CodexSource {
    fn resolve_model(&self, rows: &[ModelRow], inputs: ModelPickInputs<'_>) -> ResolvedModel {
        resolve_dynamic_model(
            Harness::Codex,
            &self.probe,
            self.default_model.as_deref(),
            false,
            rows.first().map(|r| r.key.as_str()),
            inputs,
            codex_efforts,
        )
    }

    fn resolve_effort(&self, key: Option<&str>, model_key: Option<&str>) -> Option<Tier> {
        let supported = self
            .probe
            .iter()
            .find(|m| Some(m.id.as_str()) == model_key)
            .map_or(&[][..], |m| m.supported_efforts.as_slice());
        Some(resolve_codex_effort(key, supported))
    }

    fn pty_model_menu(
        &self,
        harness: Harness,
        rows: &[ModelRow],
        model: &str,
        effort: Option<&str>,
    ) -> PtyModelMenu {
        let supported = self
            .probe
            .iter()
            .find(|m| m.id == model)
            .map_or(&[][..], |m| m.supported_efforts.as_slice());
        PtyModelMenu {
            label: model.to_string(),
            active: format!("{}:{model}", harness.as_str()),
            rows: rows.to_vec(),
            efforts: codex_efforts(supported),
            effort_label: effort.map(|e| effort_label(e).to_string()),
        }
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
        dynamic_lead_choices(&self.probe, preferred, selected, configured, codex_efforts)
    }
}

pub(super) fn build(
    cached: Option<Arc<Vec<CodexModel>>>,
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let probe = cached.unwrap_or_default();
    let selected = providers.map_or(&[][..], |p| p.codex.selected_models.as_slice());
    let (rows, empty) = dynamic_rows(&probe, selected, Brand::OpenAi, codex_efforts);
    ProviderCatalog::new(
        Harness::Codex,
        rows,
        None,
        empty,
        Arc::new(CodexSource {
            probe,
            default_model: providers.and_then(|p| p.codex.default_model.clone()),
            selected: selected.to_vec(),
        }),
    )
}
