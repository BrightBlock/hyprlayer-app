//! `ClientState`: the shell's client-local state, one JSON file per profile with one entry per
//! server target, as the webview scopes its storage per host. Never the webview's storage.

pub mod lead;
pub mod library;
pub mod scripts;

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

/// What a board table row stands for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TableRows {
    #[default]
    Agents,
    Workstreams,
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

/// Tauri's `asideView`: which panel the workstream aside shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AsideView {
    Plan,
    Goal,
    #[default]
    Changes,
}

impl AsideView {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Goal => "goal",
            Self::Changes => "changes",
        }
    }
}

/// Tauri's `sidebarWidth`: the docked projects sidebar in CSS px, `PROJECT_SIDEBAR_MIN`..`MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SidebarWidth(f32);

impl SidebarWidth {
    pub const MIN: f32 = 180.;
    pub const MAX: f32 = 360.;

    pub fn new(width: f32) -> Self {
        Self(width.clamp(Self::MIN, Self::MAX))
    }

    /// Clamped on read too, so a hand-edited file can't widen it.
    pub fn get(self) -> f32 {
        Self::new(self.0).0
    }
}

impl Default for SidebarWidth {
    fn default() -> Self {
        Self(268.)
    }
}

/// Tauri's `diffWidth`: the workstream aside's width in CSS px, `DIFF_SIDEBAR_MIN`..`MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AsideWidth(f32);

impl AsideWidth {
    pub const MIN: f32 = 380.;
    pub const MAX: f32 = 700.;

    pub fn new(width: f32) -> Self {
        Self(width.clamp(Self::MIN, Self::MAX))
    }

    pub fn get(self) -> f32 {
        Self::new(self.0).0
    }
}

impl Default for AsideWidth {
    fn default() -> Self {
        Self(420.)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostState {
    pub sidebar_collapsed: bool,
    pub sidebar_width: SidebarWidth,
    pub aside_width: AsideWidth,
    pub collapsed_projects: BTreeSet<String>,
    pub collapsed_parents: BTreeSet<String>,
    /// In the order they were pinned.
    pub pins: Vec<String>,
    pub pins_collapsed: bool,
    pub board_view: BoardView,
    pub table_rows: TableRows,
    /// The board table's detail column, closed.
    pub table_details_hidden: bool,
    pub lead_panel_hidden: bool,
    /// The server picker's Dotfiles toggle.
    pub show_dot_files: bool,
    pub diff_mode: DiffMode,
    /// Tauri's `diffHidden`: the workstream page's changes sidebar.
    pub changes_hidden: bool,
    /// The aside's picked panel, which `partialize` does store.
    pub aside_view: AsideView,
    /// Tauri's `docsCollapsed`: that sidebar's Documents card.
    pub docs_collapsed: bool,
    /// Every session's tasks panel, folded to its header.
    pub tasks_collapsed: bool,
    /// The sessions whose subagent drawer is expanded.
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub expanded_drawers: std::collections::BTreeSet<String>,
    pub lead: lead::Dock,
    pub tabs: BTreeMap<String, WsTabs>,
    pub library: library::Memory,
    pub scripts: scripts::Dock,
}

/// The quick settings' machine toggles (`serverStatsShown`, `serverAutoUpdate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Toggles {
    pub server_stats: bool,
    pub server_auto_update: bool,
}

impl Default for Toggles {
    fn default() -> Self {
        Self {
            server_stats: false,
            server_auto_update: true,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    hosts: BTreeMap<String, HostState>,
    /// Machine-wide, as the webview keeps theme and zoom out of its per-host keys.
    #[serde(default)]
    appearance: Appearance,
    #[serde(default)]
    toggles: Toggles,
    /// The Browser card's `open_with` (`hyprlayer:browser`); `None` is the system default.
    #[serde(default)]
    browser: Option<String>,
    /// Machine-wide: the desktop's last update check and the version last announced.
    #[serde(default)]
    updates: crate::update::Memory,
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

    pub fn toggles(&self) -> Toggles {
        self.file.toggles
    }

    pub fn save_toggles(&mut self, toggles: Toggles) {
        if self.file.toggles != toggles {
            self.file.toggles = toggles;
            self.writer.save(&self.file);
        }
    }

    pub fn browser(&self) -> Option<String> {
        self.file.browser.clone()
    }

    pub fn save_browser(&mut self, browser: Option<String>) {
        if self.file.browser != browser {
            self.file.browser = browser;
            self.writer.save(&self.file);
        }
    }

    pub fn updates(&self) -> crate::update::Memory {
        self.file.updates.clone()
    }

    pub fn save_updates(&mut self, memory: &crate::update::Memory) {
        if &self.file.updates != memory {
            self.file.updates = memory.clone();
            self.writer.save(&self.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AsideWidth, HostState, SidebarWidth};

    #[test]
    fn the_sidebar_width_clamps_and_survives_a_round_trip() {
        assert_eq!(SidebarWidth::new(90.).get(), SidebarWidth::MIN);
        assert_eq!(SidebarWidth::new(900.).get(), SidebarWidth::MAX);
        let dragged = HostState {
            sidebar_width: SidebarWidth::new(300.),
            aside_width: AsideWidth::new(520.),
            ..Default::default()
        };
        let text = serde_json::to_string(&dragged).unwrap();
        assert_eq!(serde_json::from_str::<HostState>(&text).unwrap(), dragged);
        let hand_edited: HostState = serde_json::from_str(r#"{"sidebar_width":4000}"#).unwrap();
        assert_eq!(hand_edited.sidebar_width.get(), SidebarWidth::MAX);
        let old: HostState = serde_json::from_str("{}").unwrap();
        assert_eq!(old.sidebar_width.get(), 268.);
        assert_eq!(old.aside_width.get(), 420.);
    }
}
