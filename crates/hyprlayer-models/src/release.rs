use serde::{Deserialize, Serialize};

/// One release's entry in the published `changelog.json`. `notes` is always the whole list, so readers that
/// predate `improvements` and `fixes` keep working; an entry from before them has only `notes`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseNotes {
    pub version: String,
    pub date: String,
    pub summary: String,
    pub notes: Vec<String>,
    /// The link-preview card's two lines, e.g. "Hyprlayer is now" and "a native desktop app.".
    #[serde(default)]
    pub headline: String,
    #[serde(default)]
    pub accent: String,
    #[serde(default)]
    pub improvements: Vec<String>,
    #[serde(default)]
    pub fixes: Vec<String>,
}

impl ReleaseNotes {
    /// The card's title: its headline and accent as one line, or the summary for an entry without them.
    pub fn title(&self) -> String {
        match (self.headline.trim(), self.accent.trim()) {
            ("", _) => self.summary.clone(),
            (headline, "") => headline.to_string(),
            (headline, accent) => format!("{headline} {accent}"),
        }
    }

    /// Every note, improvements before fixes when the entry splits them.
    pub fn all_notes(&self) -> Vec<&str> {
        match self.notes.is_empty() {
            false => self.notes.iter().map(String::as_str).collect(),
            true => self
                .improvements
                .iter()
                .chain(&self.fixes)
                .map(String::as_str)
                .collect(),
        }
    }

    /// The notes under their headings: Improvements and Fixes when the entry splits them, else one
    /// untitled group of `notes`.
    pub fn groups(&self) -> Vec<(Option<&'static str>, &[String])> {
        match self.improvements.is_empty() && self.fixes.is_empty() {
            true => vec![(None, self.notes.as_slice())],
            false => [
                ("Improvements", self.improvements.as_slice()),
                ("Fixes", self.fixes.as_slice()),
            ]
            .into_iter()
            .filter(|(_, notes)| !notes.is_empty())
            .map(|(title, notes)| (Some(title), notes))
            .collect(),
        }
    }
}
