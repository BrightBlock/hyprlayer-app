use std::collections::HashMap;
use std::sync::Arc;

use hyprlayer_core::Harness;
use hyprlayer_core::opencode::catalog::CatalogProvider;
use hyprlayer_core::opencode::support::opencode_model_is_supported;
use hyprlayer_core::settings::ProviderSettings;
use hyprlayer_ui::brand::Brand;

use super::{
    ExtraGroup, ModelPickInputs, ModelRow, ModelSource, ProviderCatalog, ResolvedModel,
    trim_unique, unique,
};
use crate::status_controls::{NO_MODELS, NONE_PICKED};

#[derive(Default)]
pub(super) struct Index {
    names: HashMap<String, (String, String)>,
    has_availability: bool,
}

impl Index {
    pub(super) fn from_providers(catalog: &[CatalogProvider]) -> Self {
        let names = catalog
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
        Self {
            names,
            has_availability,
        }
    }

    fn display_label(&self, id: &str) -> String {
        self.names
            .get(id)
            .map(|(model, _)| model.clone())
            .unwrap_or_else(|| id.rsplit('/').next().unwrap_or(id).to_string())
    }
}

struct OpencodeSource {
    index: Arc<Index>,
    has_providers: bool,
    default_model: Option<String>,
    ollama_default: Option<String>,
    selected: Vec<String>,
    filtered_selected: Vec<String>,
    ollama: Vec<String>,
}

impl ModelSource for OpencodeSource {
    fn resolve_model(&self, _rows: &[ModelRow], inputs: ModelPickInputs<'_>) -> ResolvedModel {
        let usable = |id: &String| match id.starts_with("ollama/") {
            true => {
                !self.has_providers
                    || self.ollama.contains(id)
                    || self.filtered_selected.contains(id)
            }
            false => !self.index.has_availability || self.index.names.contains_key(id),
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
                self.default_model.clone().filter(usable),
                self.ollama_default.clone(),
            ]
            .into_iter()
            .flatten()
            .chain(self.filtered_selected.iter().cloned())
            .chain(self.ollama.iter().cloned())
            .find(|m| opencode_model_is_supported(m))
        });
        let button_label = id
            .as_deref()
            .map_or_else(|| "Select a model".into(), |m| self.index.display_label(m));
        ResolvedModel {
            button_label,
            active_id: id.as_ref().map_or_else(String::new, |m| {
                format!("{}:{m}", Harness::Opencode.as_str())
            }),
            launch_value: id.clone(),
            override_value: inputs.pick.map(str::to_string),
            efforts: Vec::new(),
            key: id,
        }
    }

    fn configured_model_choices(&self) -> Vec<String> {
        let default = self
            .default_model
            .clone()
            .or_else(|| self.selected.first().cloned())
            .filter(|m| !m.is_empty());
        unique(
            default
                .into_iter()
                .chain(self.selected.iter().cloned())
                .chain(self.ollama.iter().cloned())
                .filter(|id| !id.is_empty()),
        )
    }

    fn agent_model_choices(&self) -> Vec<String> {
        trim_unique(
            self.default_model
                .iter()
                .chain(self.selected.iter())
                .chain(self.ollama.iter())
                .cloned(),
        )
    }
}

pub(super) fn build(
    cached: Option<Arc<Index>>,
    providers: Option<&ProviderSettings>,
) -> ProviderCatalog {
    let index = cached.unwrap_or_default();
    let selected = providers.map_or(&[][..], |p| p.opencode.selected_models.as_slice());
    let ollama: Vec<String> = providers
        .map_or(&[][..], |p| p.ollama.selected_models.as_slice())
        .iter()
        .map(|id| format!("ollama/{id}"))
        .collect();
    let filtered_selected: Vec<String> = selected
        .iter()
        .filter(|id| !index.has_availability || index.names.contains_key(*id))
        .cloned()
        .collect();
    let rows: Arc<[ModelRow]> = Arc::from(
        filtered_selected
            .iter()
            .map(|id| ModelRow {
                key: id.clone(),
                label: index.display_label(id),
                hint: index.names.get(id).map(|(_, p)| p.clone()),
                launch_value: Some(id.clone()),
                efforts: Vec::new(),
                unlisted: false,
                disabled: None,
                brand: Brand::OpenCode,
            })
            .collect::<Vec<_>>(),
    );
    let extra_group = (!ollama.is_empty()).then(|| {
        Arc::new(ExtraGroup {
            key: "ollama",
            label: "Ollama (local)",
            brand: Brand::Ollama,
            rows: Arc::from(
                ollama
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
                    .collect::<Vec<_>>(),
            ),
            empty: NO_MODELS,
        })
    });
    let empty = if selected.is_empty() {
        NONE_PICKED
    } else {
        NO_MODELS
    };
    ProviderCatalog::new(
        Harness::Opencode,
        rows,
        extra_group,
        empty,
        Arc::new(OpencodeSource {
            index,
            has_providers: providers.is_some(),
            default_model: providers.and_then(|p| p.opencode.default_model.clone()),
            ollama_default: providers.and_then(|p| p.ollama.default_model.clone()),
            selected: selected.to_vec(),
            filtered_selected,
            ollama,
        }),
    )
}
