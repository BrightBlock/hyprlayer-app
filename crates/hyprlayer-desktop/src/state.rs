//! `ClientState`: the shell's client-local state, one JSON file per profile with one entry per
//! server target, as the webview scopes its storage per host. Never the webview's storage.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::appearance::Appearance;
use crate::io::Io;
use crate::persist::{self, Writer};
use crate::tabs::tree::WsTabs;

const FILE: &str = "native-client-state.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoardView {
    Triage,
    #[default]
    Board,
    Table,
}

/// `useDiffMode`'s choice, shared by every diff.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffMode {
    #[default]
    Unified,
    Split,
}

impl From<DiffMode> for hyprlayer_ui::diff::Mode {
    fn from(mode: DiffMode) -> Self {
        match mode {
            DiffMode::Unified => Self::Unified,
            DiffMode::Split => Self::Split,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostState {
    pub sidebar_collapsed: bool,
    pub collapsed_projects: BTreeSet<String>,
    pub collapsed_parents: BTreeSet<String>,
    /// In the order they were pinned.
    pub pins: Vec<String>,
    pub pins_collapsed: bool,
    pub board_view: BoardView,
    pub lead_panel_hidden: bool,
    pub diff_mode: DiffMode,
    /// Tauri's `diffHidden`: the workstream page's changes sidebar.
    pub changes_hidden: bool,
    /// Tauri's `docsCollapsed`: that sidebar's Documents card.
    pub docs_collapsed: bool,
    pub tabs: BTreeMap<String, WsTabs>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    hosts: BTreeMap<String, HostState>,
    /// Machine-wide, as the webview keeps theme and zoom out of its per-host keys.
    #[serde(default)]
    appearance: Appearance,
}

pub struct ClientState {
    host: String,
    file: File,
    writer: Writer,
}

impl ClientState {
    pub fn load(config_dir: &Path, host: &str, io: Io) -> Self {
        let path = config_dir.join(FILE);
        let (file, _) = persist::load(&path);
        Self {
            host: host.to_string(),
            file,
            writer: Writer::new(path, &io),
        }
    }

    pub fn get(&self) -> HostState {
        let mut state = self.file.hosts.get(&self.host).cloned().unwrap_or_default();
        state.tabs = std::mem::take(&mut state.tabs)
            .into_iter()
            .map(|(ws, tabs)| (ws, tabs.normalized()))
            .collect();
        state
    }

    pub fn save(&mut self, state: &HostState) {
        if self.file.hosts.get(&self.host) == Some(state) {
            return;
        }
        self.file.hosts.insert(self.host.clone(), state.clone());
        self.writer.save(&self.file);
    }

    pub fn appearance(&self) -> Appearance {
        self.file.appearance.clone().normalized()
    }

    pub fn save_appearance(&mut self, appearance: &Appearance) {
        if &self.file.appearance == appearance {
            return;
        }
        self.file.appearance = appearance.clone();
        self.writer.save(&self.file);
    }
}
