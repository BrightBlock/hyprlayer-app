//! One workstream's tabs and pane tree: `paneTree.ts` and `workstreamTabs.ts` as pure data.

use std::collections::BTreeMap;

use hyprlayer_models::{Harness, PermissionMode, SessionOrigin, Stage};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

/// `AttachedDoc`: a doc this tab carries, sent with its first message and shown as a chip until
/// the session starts. A suggestion is derived per render, so only explicit docs are saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedDoc {
    pub path: String,
    pub role: String,
}

/// The role of a detected handoff doc, which leaves the tab once the next session starts.
pub const HANDOFF: &str = "handoff";

/// The doc tab kind's id.
pub const DOC: &str = "doc";

/// What a tab holds; a registered `TabKind` turns it into a view (`tabs::kinds`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabSpec {
    pub kind: String,
    /// The session, terminal or path the tab shows; `None` for an agent tab not started yet.
    pub key: Option<String>,
    pub title: String,
    /// Running before this client opened it, so closing it detaches, as `endOrDetach` does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopted: bool,
    /// Who started the session it holds, learned when its row lists, as `agentTabsSeen` is kept.
    /// A tab saved before this field names none, and closing it only detaches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    /// `dismissedSuggestions`: suggestions dismissed on this tab, never offered to it again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed_docs: Vec<String>,
    /// The status bar's picks, kept as `ShellTab` keeps them so a relaunch starts on them.
    #[serde(default, skip_serializing_if = "Picks::is_empty")]
    pub picks: Picks,
    /// `ShellTab.mode`: the mode an unstarted agent tab picked, which its composer opens in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Stage>,
    /// `handoffNudgeDismissed`: the context nudge stays away until the tab's next session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub handoff_nudge_dismissed: bool,
    /// `docs`: the tab's own attached docs. A tab saved before this field carries none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<AttachedDoc>,
    /// `ptyAgent.action`: the app action an agent tab runs, which keeps one run of it at a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Stage>,
    /// `titleLocked`: the tab holds its PTY agent's title, or an action's own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_locked: bool,
    /// A session tab opened before the server titled its session, which takes that title.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untitled: bool,
}

/// Tauri's shell fields: what a tab picked, over its session's row and Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picks {
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "known")]
    pub harness: Option<Harness>,
    /// A Claude catalog key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opencode_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "known")]
    pub permission: Option<PermissionMode>,
}

/// A value a newer build wrote reads as no pick, so `persist::load` keeps the rest of the file.
fn known<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).ok())
}

impl Picks {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl TabSpec {
    pub fn agent(title: impl Into<String>) -> Self {
        Self {
            kind: SESSION.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    pub fn keyed(kind: &str, key: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            key: Some(key.into()),
            title: title.into(),
            ..Default::default()
        }
    }

    /// A session tab seeded with the doc it was started for, as `openPlanStageTab` seeds one.
    pub fn with_doc(mut self, path: &str, role: &str) -> Self {
        self.docs.push(AttachedDoc {
            path: path.to_string(),
            role: role.to_string(),
        });
        self
    }

    /// `detachDoc`: an explicit doc is only dropped; a suggestion has nothing to drop, so its
    /// path is remembered instead and it stays detached from this tab. A handoff is detected
    /// again from the transcript, so it is remembered too.
    pub fn detach_doc(&mut self, path: &str) {
        let removed = self
            .docs
            .iter()
            .find(|d| d.path == path)
            .map(|d| d.role.clone());
        self.docs.retain(|d| d.path != path);
        let remember = removed.is_none_or(|role| role == HANDOFF);
        if remember && !self.dismissed_docs.iter().any(|p| p == path) {
            self.dismissed_docs.push(path.to_string());
        }
    }

    /// `onAttachHandoffDoc`: once per path.
    pub fn attach_doc(&mut self, doc: AttachedDoc) {
        if !self.docs.iter().any(|d| d.path == doc.path) {
            self.docs.push(doc);
        }
    }

    /// `onSessionStarted`: the session it started carries these, so the tab lets them go.
    pub fn drop_role(&mut self, role: &str) {
        self.docs.retain(|d| d.role != role);
    }
}

pub const SESSION: &str = "session";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: u32,
    pub pane: u32,
    pub spec: TabSpec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dir {
    /// `a` left of `b`.
    Row,
    /// `a` above `b`.
    Col,
}

/// `SPLIT_PANE_MIN` and the handle's width, in CSS px.
const PANE_MIN: f32 = 280.;
const HANDLE: f32 = 8.;
const PANE_HARD_MIN: f32 = 160.;

/// `canSplitExtent`: whether halving `extent` CSS px leaves each side its hard floor.
pub fn can_split_extent(extent: f32) -> bool {
    ((extent - HANDLE) / 2.).floor() >= PANE_HARD_MIN
}

/// `splitPaneFloor`: one side's floor in a split of `size`, shared out by need when both can't fit.
pub fn split_floor(size: f32, own: f32, other: f32) -> f32 {
    own.min(((size - HANDLE) * own / (own + other)).floor())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Layout {
    Leaf(u32),
    Split {
        dir: Dir,
        ratio: f32,
        a: Box<Layout>,
        b: Box<Layout>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    const UNIT: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
}

impl Layout {
    pub fn leaves(&self) -> Vec<u32> {
        match self {
            Self::Leaf(id) => vec![*id],
            Self::Split { a, b, .. } => [a.leaves(), b.leaves()].concat(),
        }
    }

    pub fn holds(&self, pane: u32) -> bool {
        match self {
            Self::Leaf(id) => *id == pane,
            Self::Split { a, b, .. } => a.holds(pane) || b.holds(pane),
        }
    }

    /// The node `path` leads to: `false` takes `a`, `true` takes `b`.
    pub fn node(&self, path: &[bool]) -> Option<&Layout> {
        path.iter().try_fold(self, |node, &right| match node {
            Self::Split { a, b, .. } => Some(if right { b.as_ref() } else { a.as_ref() }),
            Self::Leaf(_) => None,
        })
    }

    /// `minExtent`: what this subtree needs along a split running `along`.
    pub fn min_extent(&self, along: Dir) -> f32 {
        match self {
            Self::Leaf(_) => PANE_MIN,
            Self::Split { dir, a, b, .. } => {
                let (a, b) = (a.min_extent(along), b.min_extent(along));
                if *dir == along {
                    a + b
                } else {
                    a.max(b)
                }
            }
        }
    }

    fn first(&self) -> u32 {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { a, .. } => a.first(),
        }
    }

    /// `splitLeaf`: the target becomes a half-and-half split with `new` after it.
    fn split(&mut self, target: u32, dir: Dir, new: u32) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = Self::Split {
                    dir,
                    ratio: 0.5,
                    a: Box::new(Self::Leaf(target)),
                    b: Box::new(Self::Leaf(new)),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { a, b, .. } => a.split(target, dir, new) || b.split(target, dir, new),
        }
    }

    /// `removeLeaf`: the sibling subtree takes the split's place; returns that sibling's first leaf.
    fn remove(&mut self, target: u32) -> Option<u32> {
        let Self::Split { a, b, .. } = self else {
            return None;
        };
        let keep = if matches!(**a, Self::Leaf(id) if id == target) {
            Some((**b).clone())
        } else if matches!(**b, Self::Leaf(id) if id == target) {
            Some((**a).clone())
        } else {
            None
        };
        if let Some(keep) = keep {
            let heir = keep.first();
            *self = keep;
            return Some(heir);
        }
        a.remove(target).or_else(|| b.remove(target))
    }

    /// The fraction of the pane area's width and height that `pane` lays out in.
    pub fn share(&self, pane: u32) -> Option<(f32, f32)> {
        let mut rects = BTreeMap::new();
        self.rects(Rect::UNIT, &mut rects);
        rects.get(&pane).map(|r| (r.w, r.h))
    }

    fn rects(&self, r: Rect, out: &mut BTreeMap<u32, Rect>) {
        match self {
            Self::Leaf(id) => {
                out.insert(*id, r);
            }
            Self::Split { dir, ratio, a, b } => {
                let (ra, rb) = match dir {
                    Dir::Row => (
                        Rect {
                            w: r.w * ratio,
                            ..r
                        },
                        Rect {
                            x: r.x + r.w * ratio,
                            w: r.w * (1.0 - ratio),
                            ..r
                        },
                    ),
                    Dir::Col => (
                        Rect {
                            h: r.h * ratio,
                            ..r
                        },
                        Rect {
                            y: r.y + r.h * ratio,
                            h: r.h * (1.0 - ratio),
                            ..r
                        },
                    ),
                };
                a.rects(ra, out);
                b.rects(rb, out);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Archived {
    pub id: u32,
    pub spec: TabSpec,
}

/// `WsTabState`. `tabs` order is on-screen order within a pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WsTabs {
    pub tabs: Vec<Tab>,
    pub layout: Layout,
    pub active: BTreeMap<u32, u32>,
    pub focused: u32,
    /// Newest first; `tab.reopen` takes the front.
    pub archived: Vec<Archived>,
    /// Sessions and PTYs whose tab was closed here, which a later seed leaves closed, as Tauri's
    /// never-reseeded tab state does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed: Vec<String>,
}

impl Default for WsTabs {
    /// A new workstream's one "Agent" tab in pane 1.
    fn default() -> Self {
        Self {
            tabs: vec![Tab {
                id: 1,
                pane: 1,
                spec: TabSpec::agent("Agent"),
            }],
            layout: Layout::Leaf(1),
            active: BTreeMap::from([(1, 1)]),
            focused: 1,
            archived: Vec::new(),
            dismissed: Vec::new(),
        }
    }
}

impl WsTabs {
    /// `blankTabState`: no tabs yet, so the first one opened is the only one.
    pub fn blank() -> Self {
        Self {
            tabs: Vec::new(),
            active: BTreeMap::new(),
            ..Self::default()
        }
    }

    fn next_tab_id(&self) -> u32 {
        let open = self.tabs.iter().map(|t| t.id);
        let archived = self.archived.iter().map(|a| a.id);
        open.chain(archived).max().unwrap_or(0) + 1
    }

    fn next_pane_id(&self) -> u32 {
        self.layout.leaves().into_iter().max().unwrap_or(0) + 1
    }

    pub fn in_pane(&self, pane: u32) -> Vec<&Tab> {
        self.tabs.iter().filter(|t| t.pane == pane).collect()
    }

    /// `activeShellIn`: the pane's chosen tab, else its first, so one adopted into a blank pane shows.
    pub fn active_in(&self, pane: u32) -> Option<&Tab> {
        let members = self.in_pane(pane);
        let chosen = self.active.get(&pane);
        (members.iter().find(|t| Some(&t.id) == chosen))
            .or_else(|| members.first())
            .copied()
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.active_in(self.focused)
    }

    pub fn new_agent_title(&self) -> String {
        format!("Agent {}", self.next_tab_id())
    }

    /// `appendShell`: at the end of the focused pane, focused.
    pub fn append(&mut self, spec: TabSpec) -> u32 {
        let id = self.next_tab_id();
        self.tabs.push(Tab {
            id,
            pane: self.focused,
            spec,
        });
        self.active.insert(self.focused, id);
        id
    }

    /// `openSessionTab`'s `background`: added to the focused pane without showing it.
    pub fn append_background(&mut self, spec: TabSpec) -> u32 {
        let id = self.next_tab_id();
        self.tabs.push(Tab {
            id,
            pane: self.focused,
            spec,
        });
        id
    }

    /// Focuses the tab whose spec matches, restores a closed one (`openSessionTab`), or appends one.
    pub fn open(&mut self, spec: TabSpec) -> u32 {
        let same = |s: &TabSpec| s.kind == spec.kind && s.key.is_some() && s.key == spec.key;
        if let Some(id) = self.tabs.iter().find(|t| same(&t.spec)).map(|t| t.id) {
            self.focus_tab(id);
            return id;
        }
        match self.archived.iter().position(|a| same(&a.spec)) {
            Some(at) => self.restore(at),
            None => self.append(spec),
        }
    }

    /// `focusShell`: the pane is the tab's own, never one from a stale frame.
    pub fn focus_tab(&mut self, id: u32) {
        if let Some(pane) = self.tabs.iter().find(|t| t.id == id).map(|t| t.pane) {
            self.focused = pane;
            self.active.insert(pane, id);
        }
    }

    /// `setFocusedPane`: only a leaf.
    pub fn focus_pane(&mut self, pane: u32) -> bool {
        let leaf = self.layout.leaves().contains(&pane);
        if leaf {
            self.focused = pane;
        }
        leaf
    }

    /// Removes a tab; selection moves to the tab at its index, else the new last one, and an
    /// emptied pane collapses into its sibling.
    fn take(&mut self, id: u32) -> Option<Tab> {
        let at = self.tabs.iter().position(|t| t.id == id)?;
        let tab = self.tabs.remove(at);
        let siblings: Vec<u32> = self.in_pane(tab.pane).iter().map(|t| t.id).collect();
        if siblings.is_empty() {
            self.active.remove(&tab.pane);
            if let Some(heir) = self.layout.remove(tab.pane) {
                if self.focused == tab.pane {
                    self.focused = heir;
                }
            }
        } else if self.active.get(&tab.pane) == Some(&id) {
            let index = self.tabs[..at]
                .iter()
                .filter(|t| t.pane == tab.pane)
                .count();
            let next = siblings[index.min(siblings.len() - 1)];
            self.active.insert(tab.pane, next);
        }
        Some(tab)
    }

    /// `closeShell`: does nothing to the last tab, and keeps nothing to reopen.
    pub fn close(&mut self, id: u32) -> Option<Tab> {
        if self.tabs.len() <= 1 {
            return None;
        }
        self.take(id)
    }

    /// `archiveShellNow`: the front of `archived`, for `tab.reopen`.
    pub fn archive(&mut self, id: u32) -> Option<Tab> {
        if self.tabs.len() <= 1 {
            return None;
        }
        let tab = self.take(id)?;
        self.archived.insert(
            0,
            Archived {
                id: tab.id,
                spec: tab.spec.clone(),
            },
        );
        Some(tab)
    }

    /// `unarchiveShellState`: that archived tab, back in the focused pane.
    pub fn unarchive(&mut self, id: u32) -> Option<u32> {
        let at = self.archived.iter().position(|a| a.id == id)?;
        Some(self.restore(at))
    }

    pub fn reopen(&mut self) -> Option<u32> {
        (!self.archived.is_empty()).then(|| self.restore(0))
    }

    fn restore(&mut self, at: usize) -> u32 {
        let Archived { id, spec } = self.archived.remove(at);
        self.tabs.push(Tab {
            id,
            pane: self.focused,
            spec,
        });
        self.active.insert(self.focused, id);
        id
    }

    /// mod+1..8: the nth tab of the focused pane.
    pub fn select(&mut self, index: usize) -> bool {
        let Some(id) = self.in_pane(self.focused).get(index).map(|t| t.id) else {
            return false;
        };
        self.active.insert(self.focused, id);
        true
    }

    pub fn select_last(&mut self) -> bool {
        let Some(id) = self.in_pane(self.focused).last().map(|t| t.id) else {
            return false;
        };
        self.active.insert(self.focused, id);
        true
    }

    /// Next/prev wrap within the focused pane only.
    pub fn cycle(&mut self, forward: bool) -> bool {
        let ids: Vec<u32> = self.in_pane(self.focused).iter().map(|t| t.id).collect();
        if ids.len() < 2 {
            return false;
        }
        let at = self
            .active
            .get(&self.focused)
            .and_then(|a| ids.iter().position(|id| id == a))
            .unwrap_or(0);
        let next = if forward {
            (at + 1) % ids.len()
        } else {
            (at + ids.len() - 1) % ids.len()
        };
        self.active.insert(self.focused, ids[next]);
        true
    }

    /// `tab.toggleSplit` / `pane.splitDown`: a new tab in a new pane beside the focused one.
    pub fn split(&mut self, dir: Dir, spec: TabSpec) -> u32 {
        let pane = self.next_pane_id();
        if self.layout.split(self.focused, dir, pane) {
            self.focused = pane;
        }
        self.append(spec)
    }

    /// `closePaneState`: the pane goes with its tabs, which the caller then ends. Nothing is kept
    /// to reopen, and the last pane stays.
    pub fn close_pane(&mut self, pane: u32) -> Option<Vec<Tab>> {
        if self.layout.leaves().len() < 2 {
            return None;
        }
        let heir = self.layout.remove(pane)?;
        let (closed, rest): (Vec<Tab>, Vec<Tab>) =
            self.tabs.drain(..).partition(|t| t.pane == pane);
        self.tabs = rest;
        self.active.remove(&pane);
        if self.focused == pane {
            self.focused = heir;
        }
        Some(closed)
    }

    /// `pane.close` (keep tabs): the pane's tabs go after its heir's; the heir's active tab stays.
    pub fn merge_pane(&mut self, pane: u32) -> bool {
        let Some(heir) = self.layout.remove(pane) else {
            return false;
        };
        let (moved, rest): (Vec<Tab>, Vec<Tab>) = self.tabs.drain(..).partition(|t| t.pane == pane);
        self.tabs = rest;
        self.tabs
            .extend(moved.into_iter().map(|t| Tab { pane: heir, ..t }));
        self.active.remove(&pane);
        if self.focused == pane {
            self.focused = heir;
        }
        true
    }

    /// `focusPaneInDirection` over the panes laid out in a unit square.
    pub fn focus_side(&mut self, side: Side) -> bool {
        let mut rects = BTreeMap::new();
        self.layout.rects(Rect::UNIT, &mut rects);
        let Some(cur) = rects.get(&self.focused).copied() else {
            return false;
        };
        const EPS: f32 = 1e-4;
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| (a1.min(b1) - a0.max(b0)).max(0.0);
        let best = rects
            .iter()
            .filter(|(id, _)| **id != self.focused)
            .filter_map(|(id, r)| {
                let (gap, over, tie) = match side {
                    Side::Left => (
                        cur.x - (r.x + r.w),
                        overlap(cur.y, cur.y + cur.h, r.y, r.y + r.h),
                        r.y,
                    ),
                    Side::Right => (
                        r.x - (cur.x + cur.w),
                        overlap(cur.y, cur.y + cur.h, r.y, r.y + r.h),
                        r.y,
                    ),
                    Side::Up => (
                        cur.y - (r.y + r.h),
                        overlap(cur.x, cur.x + cur.w, r.x, r.x + r.w),
                        r.x,
                    ),
                    Side::Down => (
                        r.y - (cur.y + cur.h),
                        overlap(cur.x, cur.x + cur.w, r.x, r.x + r.w),
                        r.x,
                    ),
                };
                (gap >= -EPS && over > EPS).then_some((*id, gap, over, tie))
            })
            .min_by(|a, b| {
                a.1.total_cmp(&b.1)
                    .then(b.2.total_cmp(&a.2))
                    .then(a.3.total_cmp(&b.3))
            });
        match best {
            Some((id, ..)) => {
                self.focused = id;
                true
            }
            None => false,
        }
    }

    pub fn set_ratio(&mut self, path: &[bool], ratio: f32) {
        let mut node = &mut self.layout;
        for &right in path {
            match node {
                Layout::Split { a, b, .. } => node = if right { b } else { a },
                Layout::Leaf(_) => return,
            }
        }
        if let Layout::Split { ratio: r, .. } = node {
            *r = ratio.clamp(0.2, 0.8);
        }
    }

    fn drop_retired(&mut self) {
        let retired: Vec<u32> = (self.tabs.iter())
            .filter(|t| RETIRED.contains(&t.spec.kind.as_str()))
            .map(|t| t.id)
            .collect();
        // `close` keeps the last tab, so a layout of only retired tabs needs a fresh one first.
        if !retired.is_empty() && retired.len() == self.tabs.len() {
            let title = self.new_agent_title();
            self.append(TabSpec::agent(title));
        }
        retired.into_iter().for_each(|id| {
            self.close(id);
        });
    }

    /// Repairs a loaded state so every tab's pane is a leaf and every leaf has an active tab.
    pub fn normalized(mut self) -> Self {
        let leaves = self.layout.leaves();
        let first = leaves[0];
        for tab in &mut self.tabs {
            if !leaves.contains(&tab.pane) {
                tab.pane = first;
            }
        }
        if self.tabs.is_empty() {
            return Self::default();
        }
        for pane in self.layout.leaves() {
            let ids: Vec<u32> = self.in_pane(pane).iter().map(|t| t.id).collect();
            if ids.is_empty() {
                self.layout.remove(pane);
                self.active.remove(&pane);
            } else if !self.active.get(&pane).is_some_and(|a| ids.contains(a)) {
                self.active.insert(pane, ids[0]);
            }
        }
        if !self.layout.leaves().contains(&self.focused) {
            self.focused = self.layout.first();
        }
        self
    }
}

/// Kinds that used to open as tabs. A saved layout may still hold one, and nothing builds it now.
const RETIRED: [&str; 2] = ["plan", "review"];

pub fn drop_retired(tabs: &mut BTreeMap<String, WsTabs>) {
    tabs.values_mut().for_each(WsTabs::drop_retired);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_splits_only_when_both_halves_keep_their_hard_floor() {
        assert!(can_split_extent(328.));
        assert!(!can_split_extent(327.));
    }

    #[test]
    fn a_panes_share_is_its_place_in_the_layout() {
        let layout = Layout::Split {
            dir: Dir::Row,
            ratio: 0.25,
            a: Box::new(Layout::Leaf(1)),
            b: Box::new(Layout::Leaf(2)),
        };
        assert_eq!(layout.share(1), Some((0.25, 1.0)));
        assert_eq!(layout.share(2), Some((0.75, 1.0)));
        assert_eq!(layout.share(3), None);
    }

    #[test]
    fn a_split_keeps_each_side_its_floor() {
        let pair = |dir| Layout::Split {
            dir,
            ratio: 0.5,
            a: Box::new(Layout::Leaf(1)),
            b: Box::new(Layout::Leaf(2)),
        };
        assert_eq!(pair(Dir::Row).min_extent(Dir::Row), 560.);
        assert_eq!(pair(Dir::Col).min_extent(Dir::Row), 280.);
        assert_eq!(pair(Dir::Row).node(&[true]), Some(&Layout::Leaf(2)));
        assert_eq!(split_floor(1000., 280., 280.), 280.);
        assert_eq!(split_floor(408., 280., 280.), 200.);
    }

    fn kinds(ws: &WsTabs) -> Vec<&str> {
        ws.tabs.iter().map(|t| t.spec.kind.as_str()).collect()
    }

    #[test]
    fn a_saved_retired_tab_is_dropped_even_when_it_is_the_only_one() {
        let mut beside = WsTabs::default();
        beside.append(TabSpec::keyed("plan", "plans/a.md", "A"));
        let mut alone = beside.clone();
        alone.close(alone.tabs[0].id);
        let mut tabs =
            BTreeMap::from([("beside".to_string(), beside), ("alone".to_string(), alone)]);

        drop_retired(&mut tabs);

        assert_eq!(kinds(&tabs["beside"]), [SESSION]);
        assert_eq!(kinds(&tabs["alone"]), [SESSION]);
    }

    #[test]
    fn a_tab_adopted_into_a_blank_pane_is_the_one_shown() {
        let mut tabs = WsTabs::blank();
        let id = tabs.append_background(TabSpec::agent("Spawned"));
        assert_eq!(tabs.active_tab().map(|t| t.id), Some(id));
    }
}
