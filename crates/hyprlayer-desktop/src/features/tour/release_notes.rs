//! `releaseNotes.ts`: this build's changelog entry, shown once after an update. RC entries carry
//! their `-rc.N`, so each candidate shows its own notes.

use std::path::Path;
use std::sync::LazyLock;

use hyprlayer_client::client_identity::TAURI_CLIENT_ID;
use hyprlayer_core::runtime::release_notes::parse;
use hyprlayer_models::ReleaseNotes;
use serde::{Deserialize, Serialize};

use super::selection::compare_versions;
use super::APP_VERSION;
use crate::io::Io;
use crate::persist::{self, Writer};

const FILE: &str = "native-release-notes.json";

/// The card shows this many notes; the rest are under See all changes.
pub const SHOWN_NOTES: usize = 3;

static BUNDLED: LazyLock<Option<ReleaseNotes>> = LazyLock::new(|| {
    parse(include_str!("../../../../../changelog.json"))
        .ok()?
        .into_iter()
        .find(|e| e.version == APP_VERSION)
});

/// The running build's version and its changelog entry. `main` takes the bundled one; a test
/// brings its own, so What's New never depends on this crate's version having an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub notes: Option<ReleaseNotes>,
}

impl Release {
    pub fn bundled() -> Self {
        Self {
            version: APP_VERSION.to_string(),
            notes: BUNDLED.clone(),
        }
    }
}

/// The update that first ships this has no seen version, so stored state from an earlier launch means an upgrade.
pub fn notes_to_show(
    entry: Option<&ReleaseNotes>,
    seen: Option<&str>,
    stored_before: bool,
) -> Option<ReleaseNotes> {
    let entry = entry.filter(|e| !e.summary.is_empty() || !e.notes.is_empty())?;
    match seen {
        None => stored_before.then(|| entry.clone()),
        Some(seen) => compare_versions(&entry.version, seen)
            .is_gt()
            .then(|| entry.clone()),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Persisted {
    seen_version: Option<String>,
}

pub struct ReleaseNotesStore {
    state: Persisted,
    pub open: Option<ReleaseNotes>,
    /// See all changes: Settings shows this version's notes on its next visit even though they are seen.
    reveal: Option<String>,
    stored_at_launch: bool,
    writer: Writer,
    /// The card was closed this launch.
    dismissed: bool,
}

impl ReleaseNotesStore {
    pub fn load(config_dir: &Path, io: &Io) -> Self {
        let path = config_dir.join(FILE);
        let (state, stored) = persist::load(&path);
        // The Tauri app keeps its seen version inside its webview, so on a profile it ran on only
        // its client id says this is an upgrade.
        let stored_at_launch = stored || config_dir.join(TAURI_CLIENT_ID).exists();
        Self {
            state,
            open: None,
            reveal: None,
            stored_at_launch,
            writer: Writer::new(path, io),
            dismissed: false,
        }
    }

    pub fn seen_version(&self) -> Option<&str> {
        self.state.seen_version.as_deref()
    }

    /// Once per launch: opens the card, or records a fresh install's version so it never does.
    pub fn decide(&mut self, entry: Option<&ReleaseNotes>, tour_stored: bool) {
        let stored_before = tour_stored || self.stored_at_launch;
        self.open = notes_to_show(entry, self.seen_version(), stored_before);
        let fresh = self.open.is_none() && self.state.seen_version.is_none();
        if let Some(entry) = entry.filter(|_| fresh) {
            self.settle(entry.version.clone());
        }
    }

    pub fn dismiss(&mut self) {
        self.dismissed |= self.close();
    }

    pub fn see_all(&mut self) {
        self.reveal = self.open.as_ref().map(|e| e.version.clone());
        self.close();
    }

    fn close(&mut self) -> bool {
        let open = self.open.take();
        let closed = open.is_some();
        if let Some(open) = open {
            self.settle(open.version);
        }
        closed
    }

    /// Settings leaves the notes to the card while it is open, and once it was closed.
    pub fn card_says_it(&self) -> bool {
        self.open.is_some() || self.dismissed
    }

    /// Settings › General shows `entry` while it is unseen or revealed.
    pub fn in_settings(&self, entry: &ReleaseNotes) -> bool {
        self.reveal.as_deref() == Some(entry.version.as_str())
            || self
                .seen_version()
                .is_none_or(|seen| compare_versions(&entry.version, seen).is_gt())
    }

    /// A Settings visit counts as seeing `entry`; it never moves the seen version back or closes the card.
    pub fn seen_in_settings(&mut self, entry: &ReleaseNotes) {
        self.reveal = None;
        let newer = self
            .seen_version()
            .is_none_or(|seen| compare_versions(&entry.version, seen).is_gt());
        if newer {
            self.settle(entry.version.clone());
        }
    }

    fn settle(&mut self, version: String) {
        self.state.seen_version = Some(version);
        self.writer.save(&self.state);
    }
}
