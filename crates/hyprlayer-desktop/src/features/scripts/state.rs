//! The dock's state as `scriptsStore.ts` keeps it: where it sits and how tall, shared by every
//! workstream, and each workstream's own tabs and shells.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const HEIGHT_MIN: f32 = 140.0;
pub const HEIGHT_MAX: f32 = 760.0;
const HEIGHT_DEFAULT: f32 = 320.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    #[default]
    Bottom,
    Right,
}

/// Full height is a session's toggle, never saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Size {
    #[default]
    Sized,
    Maximized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockTab {
    Setup,
    Run,
    Terminal(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shown {
    #[default]
    Closed,
    Open,
}

/// Only the right column folds to its header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fold {
    #[default]
    Expanded,
    Collapsed,
}

/// A shell tab; its PTY's id once open, so a relaunch reattaches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shell {
    pub n: u32,
    pub terminal: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WsDock {
    pub shown: Shown,
    pub fold: Fold,
    pub tab: DockTab,
    pub shells: Vec<Shell>,
    /// Shell numbers never repeat.
    pub next: u32,
}

impl Default for WsDock {
    fn default() -> Self {
        Self {
            shown: Shown::Closed,
            fold: Fold::Expanded,
            tab: DockTab::Terminal(1),
            shells: vec![Shell {
                n: 1,
                terminal: None,
            }],
            next: 2,
        }
    }
}

impl WsDock {
    pub fn toggle(&mut self) {
        self.shown = match self.shown {
            Shown::Open => Shown::Closed,
            Shown::Closed => Shown::Open,
        };
    }

    pub fn select(&mut self, tab: DockTab) {
        self.tab = tab;
        self.shown = Shown::Open;
    }

    pub fn toggle_fold(&mut self) {
        self.fold = match self.fold {
            Fold::Expanded => Fold::Collapsed,
            Fold::Collapsed => Fold::Expanded,
        };
    }

    pub fn add_shell(&mut self) -> u32 {
        let n = self.next;
        self.shells.push(Shell { n, terminal: None });
        self.next += 1;
        self.select(DockTab::Terminal(n));
        n
    }

    /// The closed shell's PTY, which the caller ends; a shown one hands the dock to Run.
    pub fn close_shell(&mut self, n: u32) -> Option<String> {
        let at = self.shells.iter().position(|s| s.n == n)?;
        if self.tab == DockTab::Terminal(n) {
            self.tab = DockTab::Run;
        }
        self.shells.remove(at).terminal
    }

    pub fn set_terminal(&mut self, n: u32, terminal: String) {
        if let Some(shell) = self.shells.iter_mut().find(|s| s.n == n) {
            shell.terminal = Some(terminal);
        }
    }

    pub fn open(&self) -> bool {
        self.shown == Shown::Open
    }

    pub fn folded(&self, position: Position) -> bool {
        position == Position::Right && self.fold == Fold::Collapsed
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    pub position: Position,
    pub height: f32,
    #[serde(skip)]
    pub size: Size,
    pub workstreams: BTreeMap<String, WsDock>,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            position: Position::Bottom,
            height: HEIGHT_DEFAULT,
            size: Size::Sized,
            workstreams: BTreeMap::new(),
        }
    }
}

impl Dock {
    pub fn ws(&self, id: &str) -> WsDock {
        self.workstreams.get(id).cloned().unwrap_or_default()
    }

    pub fn ws_mut(&mut self, id: &str) -> &mut WsDock {
        self.workstreams.entry(id.to_string()).or_default()
    }

    pub fn body_height(&self) -> f32 {
        match self.size {
            Size::Sized => self.height,
            Size::Maximized => HEIGHT_MAX,
        }
    }

    /// A drag sets a height and leaves full height.
    pub fn set_height(&mut self, height: f32) {
        self.height = height.clamp(HEIGHT_MIN, HEIGHT_MAX);
        self.size = Size::Sized;
    }

    pub fn toggle_maximized(&mut self, ws: &str) {
        self.size = match self.size {
            Size::Sized => {
                let dock = self.ws_mut(ws);
                dock.shown = Shown::Open;
                dock.fold = Fold::Expanded;
                Size::Maximized
            }
            Size::Maximized => Size::Sized,
        };
    }

    pub fn toggle_position(&mut self) {
        self.position = match self.position {
            Position::Bottom => Position::Right,
            Position::Right => Position::Bottom,
        };
    }
}
