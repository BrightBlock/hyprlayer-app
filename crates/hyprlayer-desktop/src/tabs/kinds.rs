//! The seam a tab's content plugs into: a feature registers a `TabKind` under a `TabSpec::kind`
//! (`session` for chat, `terminal` for a PTY) and the pane tree asks it for the tab's view.
//! An unregistered kind renders `placeholder`.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyView, App, AppContext as _, Context, EntityId, Global, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Window, div,
};
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::Value;

use crate::tabs::tree::TabSpec;

/// Where a tab lives, handed to its kind.
#[derive(Clone, Debug)]
pub struct TabPlace {
    pub workstream: String,
    pub project: String,
    pub tab: u32,
    pub spec: TabSpec,
}

/// `open` runs while `Navigation` renders and `close` while it updates, so neither may update
/// or read the `Navigation` entity.
pub trait TabKind: 'static {
    /// Built once per open tab and kept while the tab stays open.
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView;

    /// The tab left. `archived` is `tab.archive`, which keeps it to reopen: `archiveShellNow`
    /// ends the session and marks it archived. `tab.close` ends it outright.
    fn close(&self, _place: &TabPlace, _view: Option<&AnyView>, _archived: bool, _cx: &mut App) {}

    /// Still mid-turn, so `tab.archive` asks before it stops it (`StopAgentDialog`).
    fn working(&self, _view: &AnyView, _cx: &App) -> bool {
        false
    }

    fn dirty(&self, _view: &AnyView, _cx: &App) -> bool {
        false
    }

    /// It became the focused pane's shown tab; whether its view took keyboard focus, which the
    /// shell keeps otherwise. Runs while `Navigation` renders.
    fn focus(&self, _view: &AnyView, _window: &mut Window, _cx: &mut App) -> bool {
        false
    }

    /// The tab's slice of the drive bridge's `state`.
    fn dump(&self, _view: &AnyView, _cx: &App) -> Value {
        Value::Null
    }
}

#[derive(Default)]
struct Registry(HashMap<String, Rc<dyn TabKind>>);

impl Global for Registry {}

/// The last registration of a kind wins.
pub fn register(kind: &str, tab_kind: impl TabKind, cx: &mut App) {
    cx.default_global::<Registry>()
        .0
        .insert(kind.to_string(), Rc::new(tab_kind));
}

/// What a tab learned about itself after it opened.
#[derive(Clone, Debug, Default)]
pub struct TabUpdate {
    /// The session or terminal it started, so `select_agent_tab` finds it and a relaunch reopens it.
    pub key: Option<String>,
    pub title: Option<String>,
    /// Its session's origin, once its row lists one.
    pub origin: Option<hyprlayer_models::SessionOrigin>,
    pub picks: Option<crate::tabs::tree::Picks>,
    pub mode: Option<hyprlayer_models::Stage>,
    pub nudge_dismissed: Option<bool>,
    pub adopted: Option<bool>,
    /// The provider session its PTY agent reported.
    pub session: Option<String>,
    pub default_agent_dismissed: Option<bool>,
    pub seed_agent: Option<Option<crate::tabs::tree::SeedAgent>>,
}

/// What a kind's view asks of the tabs; applied in order on the shell's next render.
#[derive(Clone, Debug)]
pub enum Change {
    Update(TabUpdate),
    /// Focuses the tab whose spec matches in the view's workstream, or appends one.
    Open(TabSpec),
    /// The view's own tab.
    Close,
    /// `detachDoc`: drop this path from the view's own tab's docs.
    DetachDoc(String),
    /// Add a doc to the view's own tab, once.
    AttachDoc(crate::tabs::tree::AttachedDoc),
    /// Drop the view's own tab's docs of this role.
    DropDocs(&'static str),
    /// The view's own tab holds no session any more (`resetSession`).
    Unbind,
    Show(u32),
    Redraft(Redraft),
}

#[derive(Clone, Debug)]
pub struct Redraft {
    pub tab: u32,
    pub session: Option<String>,
    pub was: String,
    pub text: String,
}

#[derive(Default)]
struct Changes {
    host: Option<EntityId>,
    queued: Vec<(TabPlace, Change)>,
}

impl Global for Changes {}

/// Registers the shell entity that drains queued tab changes on render.
pub fn set_host(host: EntityId, cx: &mut App) {
    cx.default_global::<Changes>().host = Some(host);
}

/// How a kind's view writes back to its tab.
pub fn update(place: &TabPlace, update: TabUpdate, cx: &mut App) {
    request(place, Change::Update(update), cx);
}

/// Queued, never applied in place: a view's handler runs while the shell may be mid-update.
pub fn request(place: &TabPlace, change: Change, cx: &mut App) {
    let changes = cx.default_global::<Changes>();
    changes.queued.push((place.clone(), change));
    if let Some(host) = changes.host {
        cx.notify(host);
    }
}

pub fn open_session(place: &TabPlace, session: &str, title: &str, cx: &mut App) {
    request(
        place,
        Change::Open(TabSpec::keyed(crate::tabs::tree::SESSION, session, title)),
        cx,
    );
}

pub fn take_changes(cx: &mut App) -> Vec<(TabPlace, Change)> {
    std::mem::take(&mut cx.default_global::<Changes>().queued)
}

pub fn is_registered(kind: &str, cx: &App) -> bool {
    cx.try_global::<Registry>()
        .is_some_and(|r| r.0.contains_key(kind))
}

pub fn get(kind: &str, cx: &App) -> Option<Rc<dyn TabKind>> {
    cx.try_global::<Registry>()?.0.get(kind).cloned()
}

pub fn open(place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
    match get(&place.spec.kind, cx) {
        Some(kind) => kind.open(place, window, cx),
        None => placeholder(&place.spec.title, cx),
    }
}

/// What a tab shows until its kind has content for it.
pub fn placeholder(title: &str, cx: &mut App) -> AnyView {
    let title = SharedString::from(title.to_string());
    cx.new(|_| Placeholder { title }).into()
}

struct Placeholder {
    title: SharedString,
}

impl Render for Placeholder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .text_color(t.ink_4)
            .child(icon(Key::Agents, Size::Lg))
            .child(div().typed(Type::Ui).child(self.title.clone()))
    }
}
