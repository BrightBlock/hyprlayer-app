//! The seam a tab's content plugs into: a feature registers a `TabKind` under a `TabSpec::kind`
//! (`session` for chat, `terminal` for a PTY) and the pane tree asks it for the tab's view.
//! An unregistered kind renders `placeholder`.

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    div, AnyView, App, AppContext as _, Context, Global, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window,
};
use hyprlayer_ui::icon::{icon, Key, Size};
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

    /// `tab.archive` passes `end: false`, `tab.close` (and closing a pane's agents) `end: true`.
    fn close(&self, _place: &TabPlace, _view: &AnyView, _end: bool, _cx: &mut App) {}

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

pub fn get(kind: &str, cx: &App) -> Option<Rc<dyn TabKind>> {
    cx.try_global::<Registry>()?.0.get(kind).cloned()
}

pub fn open(place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
    match get(&place.spec.kind, cx) {
        Some(kind) => kind.open(place, window, cx),
        None => cx
            .new(|_| Placeholder {
                title: place.spec.title.clone().into(),
            })
            .into(),
    }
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
