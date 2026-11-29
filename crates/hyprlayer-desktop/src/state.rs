//! `ClientState`: the shell's client-local state, one JSON file per profile with one entry per
//! server target, as the webview scopes its storage per host. Never the webview's storage.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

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
    pub tabs: BTreeMap<String, WsTabs>,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    hosts: BTreeMap<String, HostState>,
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
        let file = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let (writes, mut rx) = unbounded_channel::<String>();
        io.handle().spawn(async move {
            while let Some(mut raw) = rx.recv().await {
                while let Ok(newer) = rx.try_recv() {
                    raw = newer;
                }
                let path = path.clone();
                let written = tokio::task::spawn_blocking(move || {
                    std::fs::write(&path, raw).map_err(|e| (path, e))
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
        self.file.hosts.get(&self.host).cloned().unwrap_or_default()
    }

    /// One writer on the io thread, which skips to the newest pending state.
    pub fn save(&mut self, state: &HostState) {
        if self.file.hosts.get(&self.host) == Some(state) {
            return;
        }
        self.file.hosts.insert(self.host.clone(), state.clone());
        if let Ok(raw) = serde_json::to_string(&self.file) {
            let _ = self.writes.send(raw);
        }
    }
}
