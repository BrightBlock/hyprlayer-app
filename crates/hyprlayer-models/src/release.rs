use serde::{Deserialize, Serialize};

/// One release's entry in the published `changelog.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct ReleaseNotes {
    pub version: String,
    pub date: String,
    pub summary: String,
    pub notes: Vec<String>,
}
