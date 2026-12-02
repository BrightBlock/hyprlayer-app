//! `ClientState`: the shell's client-local state, one JSON file per profile with one entry per
//! server target, as the webview scopes its storage per host. Never the webview's storage.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::appearance::Appearance;
use crate::io::Io;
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

/// Tauri's `diffWidth`: the workstream aside's width in CSS px, `DIFF_SIDEBAR_MIN`..`MAX`.
/// Kept out of `HostState`, since `partialize` leaves it out of the webview's stored keys.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AsideWidth(f32);

impl AsideWidth {
    const MIN: f32 = 380.;
    const MAX: f32 = 700.;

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
    pub collapsed_projects: BTreeSet<String>,
    pub collapsed_parents: BTreeSet<String>,
    /// In the order they were pinned.
    pub pins: Vec<String>,
    pub pins_collapsed: bool,
    pub board_view: BoardView,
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
    pub lead: crate::features::lead::state::Dock,
    pub tabs: BTreeMap<String, WsTabs>,
    pub scripts: crate::features::scripts::state::Dock,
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
}

pub struct ClientState {
    host: String,
    file: File,
    writes: UnboundedSender<String>,
}

impl ClientState {
    /// A missing or unreadable file starts from defaults.
    pub fn load(config_dir: &Path, host: &str, io: Io) -> Self {
        let path = config_dir.join(FILE);
        let file = match std::fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
                // Kept for a look rather than overwritten by the first save.
                log::warn!(
                    "{} is unreadable ({e}); starting from defaults",
                    path.display()
                );
                let _ = std::fs::rename(&path, path.with_extension("json.bad"));
                File::default()
            }),
            Err(_) => File::default(),
        };
        let (writes, mut rx) = unbounded_channel::<String>();
        io.handle().spawn(async move {
            while let Some(mut raw) = rx.recv().await {
                while let Ok(newer) = rx.try_recv() {
                    raw = newer;
                }
                let path = path.clone();
                // A crash mid-write leaves the previous file whole.
                let written = tokio::task::spawn_blocking(move || {
                    let tmp = path.with_extension("json.tmp");
                    std::fs::write(&tmp, raw)
                        .and_then(|()| std::fs::rename(&tmp, &path))
                        .map_err(|e| (path, e))
                });
                if let Ok(Err((path, e))) = written.await {
                    log::warn!("could not save {}: {e}", path.display());
                }
            }
        });
        Self {
            host: host.to_string(),
            file,
            writes,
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

    /// One writer on the io thread, which skips to the newest pending state.
    pub fn save(&mut self, state: &HostState) {
        if self.file.hosts.get(&self.host) == Some(state) {
            return;
        }
        self.file.hosts.insert(self.host.clone(), state.clone());
        self.write();
    }

    pub fn appearance(&self) -> Appearance {
        self.file.appearance.clone().normalized()
    }

    pub fn save_appearance(&mut self, appearance: &Appearance) {
        if &self.file.appearance == appearance {
            return;
        }
        self.file.appearance = appearance.clone();
        self.write();
    }

    pub fn toggles(&self) -> Toggles {
        self.file.toggles
    }

    pub fn save_toggles(&mut self, toggles: Toggles) {
        if self.file.toggles != toggles {
            self.file.toggles = toggles;
            self.write();
        }
    }

    pub fn browser(&self) -> Option<String> {
        self.file.browser.clone()
    }

    pub fn save_browser(&mut self, browser: Option<String>) {
        if self.file.browser != browser {
            self.file.browser = browser;
            self.write();
        }
    }

    fn write(&self) {
        if let Ok(raw) = serde_json::to_string(&self.file) {
            let _ = self.writes.send(raw);
        }
    }
}
