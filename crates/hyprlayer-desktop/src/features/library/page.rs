//! The Library page (`LibraryView.tsx`, `PaneFrame`): nav, resizable list and detail, or the empty
//! shelf. One `Search` drives every read; each read is a `Query` keyed by what it asks.

use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    deferred, div, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState, MouseButton,
    ParentElement as _, Pixels, Point, Render, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::index::{DocCounts, DocMeta, QueryResult, ThoughtQuery};
use hyprlayer_core::runtime::projects::{ConfigSummary, ProjectView};
use hyprlayer_ui::button::{web_button_state, Look, Scale};
use hyprlayer_ui::dialog::{sized, title, Size};
use hyprlayer_ui::note::error_note;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::select::Menus;
use hyprlayer_ui::splitter::{self, Axis, Extent};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use crate::events::Topic;
use crate::features::files::editor::TextEditor;
use crate::features::files::Save;
use crate::navigation::{Drawer, Navigation, ShellServices};
use crate::query::{fetch, Query};

use super::detail::{DetailEvent, DocDetail};
use super::model::{
    doc_title, Filters, Memory, Search, LIST_MAX, LIST_MIN, LIST_W, NAV_W, PAGE, SIDE_PANEL_MIN,
};
use super::sync::ThoughtsSync;
use super::{Anchors, Leave};

type ListQuery = Entity<Query<ThoughtQuery, QueryResult>>;
type CountKey = (Option<String>, Option<ThoughtQuery>);
type CountQuery = Entity<Query<CountKey, DocCounts>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Scope,
    Find,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Popup {
    None,
    Filters,
    Sort,
    Picker(Anchor),
}

/// The row menu (`MailRowMenu`), at the press.
#[derive(Clone, Debug)]
pub struct RowMenu {
    pub id: String,
    pub unread: bool,
    pub at: Point<Pixels>,
}

/// `‹ project › Library › <box> › <doc>`, for the title bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Breadcrumb {
    /// The project the Library was opened from (`from`), with its label.
    pub back: Option<(String, String)>,
    pub boxed: &'static str,
    pub doc: Option<String>,
}

impl Breadcrumb {
    pub fn segments(&self) -> Vec<String> {
        ["Library".to_string(), self.boxed.to_string()]
            .into_iter()
            .chain(self.doc.clone())
            .collect()
    }

    pub fn dump(&self) -> Value {
        json!({
            "back": self.back.as_ref().map(|(path, label)| json!({ "path": path, "label": label })),
            "segments": self.segments(),
        })
    }
}

/// Only a save the prompt started moves on when it lands; any other close leaves it asking.
#[derive(Clone, Debug, PartialEq)]
enum Prompt {
    Asking(Target),
    Saving(Target),
}

impl Prompt {
    fn dump(&self) -> Value {
        let (state, target) = match self {
            Self::Asking(t) => ("asking", t),
            Self::Saving(t) => ("saving", t),
        };
        let target = match target {
            Target::Doc(id) => json!({ "doc": id }),
            Target::Project(name) => json!({ "project": name }),
            Target::Leave(leave) => json!({ "leave": leave.dump() }),
        };
        json!({ "state": state, "target": target })
    }
}

/// Where the blocked navigation was going: another doc, another project's Library, or away.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    Doc(Option<String>),
    Project(Option<String>),
    Leave(Leave),
}

pub struct LibraryPage {
    pub(super) nav: WeakEntity<Navigation>,
    pub search: Search,
    /// The project path the Library was opened from, for the back crumb.
    pub from: Option<String>,
    pub selected: Option<String>,
    /// The doc on screen, and the next one while its first read is in flight (`keepPreviousData`).
    detail: Option<(Entity<DocDetail>, Subscription)>,
    next: Option<(Entity<DocDetail>, Subscription)>,
    /// The unsaved-changes prompt and the doc it would open.
    pending: Option<Prompt>,
    pages: u32,
    list: Option<(Search, u32, ListQuery)>,
    /// The last list read, shown while a new key loads (`keepPreviousData`).
    stale: Option<ListQuery>,
    counts: Option<(Option<String>, Filters, CountQuery)>,
    /// Unscoped and unfiltered: whether the library is empty at all.
    totals: CountQuery,
    pub(super) search_input: Entity<InputState>,
    pub(super) picker_input: Entity<InputState>,
    pub(super) tag_input: Entity<InputState>,
    pub(super) menus: Entity<Menus>,
    pub popup: Popup,
    pub picker_active: usize,
    pub menu: Option<RowMenu>,
    pub(super) list_state: ListState,
    pub(super) list_view: Entity<super::list::LibraryListView>,
    pub(super) list_entries: Vec<super::list::ListEntry>,
    pub(super) list_keys: Vec<String>,
    pub(super) anchors: Anchors,
    /// Each painted row's id and its child index in the scroller.
    pub(super) row_slots: Vec<(String, usize)>,
    #[cfg(test)]
    pub(super) built_rows: std::rc::Rc<std::cell::Cell<usize>>,
    #[cfg(test)]
    pub(super) test_result: Option<QueryResult>,
    pub(super) list_focus: FocusHandle,
    pub(super) nav_scroll: ScrollHandle,
    /// Whether the nav and the list overflowed last frame, so their scrollbar takes width.
    pub(super) gutters: [bool; 2],
    /// The arrow keys went to the list once rows first showed after arriving.
    pub(super) arrived: bool,
    /// True while `Route::Library` is shown; off-route observers must not re-attach sync or steal focus.
    pub(super) active: bool,
    /// While dragging the list's edge: the press's x and the width then.
    drag: Option<(Pixels, f32)>,
    pub memory: Memory,
    /// `LibrarySyncButton`'s, the Library's only auto-syncing one.
    pub sync: Entity<ThoughtsSync>,
    arrival_signal: Entity<()>,
    search_debounce: Option<gpui::Task<()>>,
    #[cfg(test)]
    pub(crate) sync_updates: usize,
    _subscriptions: Vec<Subscription>,
}

pub(super) fn query<K: Clone + Send + 'static, T: Send + 'static, V: 'static>(
    key: K,
    topics: &'static [Topic],
    read: crate::query::Fetch<K, T>,
    cx: &mut Context<V>,
) -> Entity<Query<K, T>> {
    let services = cx.global::<ShellServices>().clone();
    let entity = cx.new(|cx| Query::new(key, topics, read, services.connection, services.io, cx));
    cx.observe(&entity, |_, _, cx| cx.notify()).detach();
    entity
}

impl LibraryPage {
    pub fn new(
        nav: WeakEntity<Navigation>,
        memory: Memory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search titles, bodies, tickets"));
        let picker_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find a project"));
        let tag_input = cx.new(|cx| InputState::new(window, cx).placeholder("Exact tag"));
        let subscriptions = vec![
            cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    this.update_debounced(cx, |s| s.q = q);
                }
            }),
            cx.subscribe(&picker_input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.picker_active = 0;
                    cx.notify();
                }
            }),
            cx.subscribe(&tag_input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let tag = input.read(cx).value().to_string();
                    this.update_debounced(cx, |s| s.filters.tag = (!tag.is_empty()).then_some(tag));
                }
            }),
        ];
        // `refetchOnWindowFocus` for the sync status reads.
        let refocus = cx.observe_window_activation(window, |_, window, cx| {
            if window.is_window_active() {
                super::sync::refetch_all(cx);
            }
        });
        let totals = query(
            (None, None),
            &[Topic::DocLists],
            fetch(|c: Arc<RpcClient>, (p, f): CountKey| async move { c.count_docs(p, f).await }),
            cx,
        );
        let bootstrap_sub = cx
            .try_global::<crate::services::Services>()
            .map(|s| s.bootstrap.clone())
            .map(|b| {
                cx.observe(&b, |this, _, cx| {
                    if this.active {
                        this.sync_thoughts(false, cx);
                    }
                    cx.notify();
                })
            });
        let arrival_signal = cx.new(|_| ());
        let arrival_focus = cx.observe_in(&arrival_signal, window, |this, _, window, cx| {
            this.focus_on_arrival(window, cx);
        });
        let list_state = ListState::new(0, ListAlignment::Top, gpui::px(200.0))
            .with_uniform_item_height(gpui::px(88.0));
        {
            let weak = cx.weak_entity();
            let metrics = list_state.clone();
            list_state.set_scroll_handler(move |event, _, cx| {
                // `gpui::List` passes pre-scroll `visible_range`, so widen the fast gate and
                // check the post-scroll pixel distance once the borrow drops.
                if event.count > 0 && event.visible_range.end + 12 >= event.count {
                    let weak = weak.clone();
                    let metrics = metrics.clone();
                    cx.defer(move |cx| {
                        let (max, offset) = (
                            metrics.max_offset_for_scrollbar().y,
                            metrics.scroll_px_offset_for_scrollbar().y,
                        );
                        if max <= gpui::px(0.5) || f32::from(max + offset) < 200.0 {
                            let _ = weak.update(cx, |this, cx| {
                                if this.has_more(cx) && !this.loading(cx) {
                                    this.next_page(cx);
                                }
                            });
                        }
                    });
                }
            });
        }
        let list_view = {
            let page = cx.weak_entity();
            let state = list_state.clone();
            cx.new(|_| super::list::LibraryListView::new(page, state))
        };
        let mut this = Self {
            nav,
            search: Search::default(),
            from: None,
            selected: None,
            detail: None,
            next: None,
            pending: None,
            pages: 1,
            list: None,
            stale: None,
            counts: None,
            totals,
            search_input,
            picker_input,
            tag_input,
            menus: cx.new(|_| Menus::default()),
            popup: Popup::None,
            picker_active: 0,
            menu: None,
            list_state,
            list_view,
            list_entries: Vec::new(),
            list_keys: Vec::new(),
            anchors: Anchors::default(),
            row_slots: Vec::new(),
            #[cfg(test)]
            built_rows: std::rc::Rc::default(),
            #[cfg(test)]
            test_result: None,
            list_focus: cx.focus_handle(),
            nav_scroll: ScrollHandle::new(),
            gutters: [false; 2],
            arrived: false,
            active: true,
            drag: None,
            memory,
            sync: cx.new(|_| ThoughtsSync::new()),
            arrival_signal,
            search_debounce: None,
            #[cfg(test)]
            sync_updates: 0,
            _subscriptions: subscriptions
                .into_iter()
                .chain([refocus, arrival_focus])
                .chain(bootstrap_sub)
                .collect(),
        };
        this.sync_thoughts(false, cx);
        this
    }

    pub(super) fn pause(&mut self, cx: &mut Context<Self>) {
        self.active = false;
        self.sync.update(cx, |s, cx| s.follow(None, cx));
    }

    pub(super) fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active = true;
        self.arrived = false;
        self.sync_thoughts(true, cx);
        self.focus_on_arrival(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn list_query(&self) -> Option<ListQuery> {
        self.list.as_ref().map(|(_, _, q)| q.clone())
    }

    #[cfg(test)]
    pub(crate) fn list_focus_handle(&self) -> FocusHandle {
        self.list_focus.clone()
    }

    fn focus_on_arrival(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.active || self.arrived || self.result(cx).is_none_or(|r| r.items.is_empty()) {
            return;
        }
        self.arrived = true;
        let typing = [&self.search_input, &self.picker_input, &self.tag_input]
            .iter()
            .any(|i| i.read(cx).focus_handle(cx).is_focused(window));
        if !typing {
            let this = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if !this.active {
                        return;
                    }
                    let typing = [&this.search_input, &this.picker_input, &this.tag_input]
                        .iter()
                        .any(|i| i.read(cx).focus_handle(cx).is_focused(window));
                    if !typing {
                        this.list_focus.focus(window, cx);
                    }
                });
            });
        }
    }

    fn sync_thoughts(&mut self, revisit: bool, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        let path = self.sync_path(cx);
        self.sync.update(cx, |s, cx| {
            s.follow(path, cx);
            if revisit {
                s.revisit(cx);
            }
        });
        #[cfg(test)]
        {
            self.sync_updates += 1;
        }
    }

    /// Entering the page: `search`, `from` and the open doc as the opener chose them.
    pub fn arrive(
        &mut self,
        search: Search,
        from: Option<String>,
        doc: Option<String>,
        memory: Memory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active = true;
        self.memory = memory;
        self.from = from;
        self.popup = Popup::None;
        self.menu = None;
        self.arrived = false;
        let q = search.q.clone();
        let tag = search.filters.tag.clone().unwrap_or_default();
        self.search = search;
        self.search_input
            .update(cx, |s, cx| s.set_value(q, window, cx));
        self.tag_input
            .update(cx, |s, cx| s.set_value(tag, window, cx));
        self.search_debounce = None;
        self.pages = 1;
        self.sync(cx);
        self.sync_thoughts(true, cx);
        self.focus_on_arrival(window, cx);
        if doc != self.selected {
            if self.dirty(cx) {
                cx.defer_in(window, move |page, window, cx| page.select(doc, window, cx));
            } else {
                self.show(doc, false, window, cx);
            }
        }
    }

    /// New thought, defaulting to the scope's project.
    pub(super) fn new_doc(&self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.search.project.clone();
        let _ = self.nav.update(cx, |n, cx| n.new_doc(scope, window, cx));
    }

    pub fn shown(&self) -> Option<&Entity<DocDetail>> {
        self.detail.as_ref().or(self.next.as_ref()).map(|(d, _)| d)
    }

    pub(super) fn editor(&self, cx: &App) -> Option<WeakEntity<TextEditor>> {
        self.detail
            .as_ref()
            .map(|(d, _)| d.read(cx).editor.downgrade())
    }

    pub(super) fn dirty(&self, cx: &App) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|(d, _)| d.read(cx).dirty(cx))
    }

    /// Every way a doc opens: a row, the arrows, a related link, arriving. Unsaved changes ask first.
    pub fn select(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if id == self.selected {
            return;
        }
        if self.dirty(cx) {
            self.ask(Target::Doc(id), window, cx);
            return;
        }
        self.show(id, true, window, cx);
    }

    fn show(
        &mut self,
        id: Option<String>,
        remember: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected = id.clone();
        if remember {
            self.remember_doc(cx);
        }
        match id {
            None => {
                self.detail = None;
                self.next = None;
            }
            Some(id) => {
                let page = cx.weak_entity();
                let detail = cx.new(|cx| DocDetail::new(id, page, window, cx));
                let sub = cx.subscribe_in(&detail, window, Self::on_detail);
                self.next = Some((detail, sub));
            }
        }
        cx.notify();
    }

    fn on_detail(
        &mut self,
        detail: &Entity<DocDetail>,
        event: &DetailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DetailEvent::Ready if self.next.as_ref().is_some_and(|(d, _)| d == detail) => {
                // The shown doc stays editable while the next one reads, so it may be dirty now.
                if !self.dirty(cx) {
                    self.detail = self.next.take();
                } else if self.pending.is_none() {
                    self.ask(Target::Doc(self.selected.clone()), window, cx);
                }
            }
            DetailEvent::Saved => {
                if let Some(Prompt::Saving(target)) = self.pending.clone() {
                    self.pending = None;
                    window.close_dialog(cx);
                    self.proceed(target, window, cx);
                }
            }
            DetailEvent::SaveFailed => {
                if let Some(Prompt::Saving(target)) = self.pending.take() {
                    self.pending = Some(Prompt::Asking(target));
                }
            }
            DetailEvent::Ready => {}
        }
        cx.notify();
    }

    /// `useLibraryScope`'s doc: with the last search, and with its project's.
    fn remember_doc(&mut self, cx: &mut Context<Self>) {
        self.memory.last_doc = self.selected.clone();
        if let Some(project) = self.search.project.clone() {
            match &self.selected {
                Some(id) => self.memory.doc_by_project.insert(project, id.clone()),
                None => self.memory.doc_by_project.remove(&project),
            };
        }
        self.persist(cx);
    }

    /// The `useBlocker` prompt: Save, then go; Discard, then go; or stay.
    pub(super) fn ask(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        self.pending = Some(Prompt::Asking(target));
        let page = cx.entity();
        window.open_dialog(cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let shown = page.read(cx).detail.as_ref().map(|(d, _)| d.clone());
            let (saving, error) = shown.map_or((false, None), |d| {
                let editor = d.read(cx).editor.read(cx);
                (editor.saving(), editor.error().cloned())
            });
            let go = |discard: bool| {
                let page = page.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    page.update(cx, |p, cx| p.answer(discard, window, cx));
                }
            };
            let stay = {
                let page = page.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    page.update(cx, |p, cx| p.stay(cx));
                    window.close_dialog(cx);
                }
            };
            let closed = {
                let page = page.clone();
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    page.update(cx, |p, cx| p.stay(cx));
                }
            };
            sized(dialog, Size::Md, window)
                .close_button(false)
                .on_close(closed)
                .title(title("Unsaved changes"))
                .child(tracked(
                    "doc-unsaved",
                    div()
                        .relative()
                        .typed(Type::Body)
                        .line_height(gpui::relative(1.65))
                        .text_color(t.ink_dim)
                        .child("This document has unsaved changes."),
                ))
                .children(error.map(|e| {
                    tracked(
                        "doc-unsaved-error",
                        error_note(e.message, e.remedy, cx).relative(),
                    )
                }))
                .footer(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap(zpx(8.0))
                        .child(tracked(
                            "doc-unsaved-cancel",
                            web_button_state(
                                "doc-unsaved-cancel",
                                "Cancel",
                                Look::Ghost,
                                Scale::Md,
                                false,
                                saving,
                                cx,
                            )
                            .when(!saving, |b| b.on_click(stay)),
                        ))
                        .child(tracked(
                            "doc-unsaved-discard",
                            web_button_state(
                                "doc-unsaved-discard",
                                "Discard",
                                Look::Ghost,
                                Scale::Md,
                                false,
                                saving,
                                cx,
                            )
                            .when(!saving, |b| b.on_click(go(true))),
                        ))
                        .child(tracked(
                            "doc-unsaved-save",
                            web_button_state(
                                "doc-unsaved-save",
                                "Save",
                                Look::Primary,
                                Scale::Md,
                                saving,
                                false,
                                cx,
                            )
                            .when(!saving, |b| b.on_click(go(false))),
                        )),
                )
        });
    }

    fn answer(&mut self, discard: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = match self.pending.take() {
            Some(Prompt::Asking(t) | Prompt::Saving(t)) => t,
            None => return,
        };
        match (discard, self.detail.as_ref().map(|(d, _)| d.clone())) {
            // A save that landed while the prompt was up leaves nothing to save.
            (false, Some(detail)) if detail.read(cx).dirty(cx) => {
                self.pending = Some(Prompt::Saving(target));
                detail.update(cx, |d, cx| d.save(window, cx));
            }
            _ => {
                if discard {
                    // Or the next read's landing would ask about the discarded edits again.
                    self.detail = None;
                }
                window.close_dialog(cx);
                self.proceed(target, window, cx);
            }
        }
    }

    /// Cancel: a doc that read while the prompt was up is dropped, and the shown doc stays selected.
    fn stay(&mut self, cx: &mut Context<Self>) {
        if self.pending.take().is_none() {
            return;
        }
        if let (Some(_), Some((shown, _))) = (&self.next, &self.detail) {
            self.selected = Some(shown.read(cx).id.clone());
            self.next = None;
            self.remember_doc(cx);
        }
        cx.notify();
    }

    /// A leave `go` held: ask, or go on if the edits went meanwhile. A prompt already up keeps it.
    pub(super) fn leave(&mut self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        match (self.pending.is_some(), self.dirty(cx)) {
            (true, _) => {}
            (false, true) => self.ask(Target::Leave(leave), window, cx),
            (false, false) => self.go_on(leave, window, cx),
        }
    }

    /// Leaving reads this page, so it waits for this update to end.
    fn go_on(&self, leave: Leave, window: &mut Window, cx: &mut Context<Self>) {
        let nav = self.nav.clone();
        window.defer(cx, move |_, cx| {
            let _ = nav.update(cx, |n, cx| n.finish_leave(leave, cx));
        });
    }

    fn proceed(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Doc(id) if id == self.selected && self.next.is_some() => {
                self.detail = self.next.take();
            }
            Target::Doc(id) => self.show(id, true, window, cx),
            Target::Project(name) => {
                self.detail = None;
                self.update(cx, |s| s.project = name);
            }
            Target::Leave(leave) => {
                // Discarded: the doc reads again from disk for the return.
                if self.detail.is_none() {
                    self.show(self.selected.clone(), false, window, cx);
                }
                self.go_on(leave, window, cx);
            }
        }
        cx.notify();
    }

    /// Changes the search, re-keys the reads, and remembers it as `useLibraryScope` does.
    pub fn update(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Search)) {
        self.apply_search(false, cx, change);
    }

    fn update_debounced(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Search)) {
        self.apply_search(true, cx, change);
    }

    fn apply_search(
        &mut self,
        debounce: bool,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Search),
    ) {
        let before = self.search.clone();
        change(&mut self.search);
        if self.search == before {
            return;
        }
        // A new scope closes the doc, unless that would drop its unsaved changes.
        if self.search.project != before.project && !self.dirty(cx) {
            self.selected = None;
            self.detail = None;
            self.next = None;
            self.memory.last_doc = None;
        }
        // Picking a box or a project closes the nav drawer it was picked from.
        if self.search.boxed != before.boxed || self.search.project != before.project {
            let _ = self.nav.update(cx, |n, _| {
                if n.drawer == Some(Drawer::Library) {
                    n.set_drawer(None);
                }
            });
        }
        self.pages = 1;
        self.list_state.scroll_to(ListOffset::default());
        let search = self.search.clone();
        if let Some(project) = &search.project {
            self.memory.last_project = Some(project.clone());
            self.memory
                .by_project
                .insert(project.clone(), search.clone());
        }
        self.memory.last_search = Some(search);
        if debounce {
            const SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);
            self.search_debounce = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SEARCH_DEBOUNCE).await;
                let _ = this.update(cx, |this, cx| {
                    this.search_debounce = None;
                    this.persist(cx);
                    this.sync(cx);
                });
            }));
            cx.notify();
        } else {
            self.search_debounce = None;
            self.persist(cx);
            self.sync(cx);
        }
    }

    /// The shell sets `last_project` on a project visit too, so only a scope here moves it.
    pub(super) fn persist(&self, cx: &mut Context<Self>) {
        let mine = self.memory.clone();
        let _ = self.nav.update(cx, |n, _| {
            let last_project = mine
                .last_project
                .clone()
                .filter(|_| self.search.project.is_some());
            n.state.library = Memory {
                last_project: last_project.or(n.state.library.last_project.take()),
                ..mine
            };
            n.save();
        });
    }

    /// One read per key: a new key starts a new query and keeps the old rows until it lands.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let keyed = |l: &(Search, u32, ListQuery)| l.0 == self.search && l.1 == self.pages;
        if !self.list.as_ref().is_some_and(keyed) {
            let read = query(
                self.search.list_query(self.pages),
                &[Topic::DocLists],
                fetch(|c: Arc<RpcClient>, q: ThoughtQuery| async move { c.query_docs(q).await }),
                cx,
            );
            cx.observe(&read, |this, _, cx| {
                if this.active
                    && !this.arrived
                    && this.result(cx).is_some_and(|r| !r.items.is_empty())
                {
                    this.arrival_signal.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();
            let previous = self.list.replace((self.search.clone(), self.pages, read));
            if let Some((_, _, old)) = previous.filter(|(_, _, q)| q.read(cx).last().is_some()) {
                self.stale = Some(old);
            }
        }
        let (project, filters) = (self.search.project.clone(), self.search.filters.clone());
        let same = |c: &(Option<String>, Filters, CountQuery)| c.0 == project && c.1 == filters;
        if !self.counts.as_ref().is_some_and(same) {
            let read = query(
                (project.clone(), self.search.count_filters()),
                &[Topic::DocLists],
                fetch(
                    |c: Arc<RpcClient>, (p, f): CountKey| async move { c.count_docs(p, f).await },
                ),
                cx,
            );
            self.counts = Some((project, filters, read));
        }
        self.sync_thoughts(false, cx);
        cx.notify();
    }

    pub(super) fn invalidate(&mut self, cx: &mut Context<Self>) {
        let lists = self.list.iter().map(|(_, _, q)| q.clone());
        for q in lists {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
        if let Some((_, _, q)) = &self.counts {
            q.update(cx, |q, cx| q.invalidate(cx));
        }
        self.totals.update(cx, |q, cx| q.invalidate(cx));
    }

    /// `scroll_area`'s report for the nav (0) or the list (1).
    pub(super) fn gutter(
        &self,
        which: usize,
        cx: &Context<Self>,
    ) -> impl Fn(bool, &mut App) + 'static {
        let weak = cx.weak_entity();
        move |over, cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.gutters[which] != over {
                    this.gutters[which] = over;
                    cx.notify();
                }
            });
        }
    }

    pub(super) fn next_page(&mut self, cx: &mut Context<Self>) {
        self.pages += 1;
        self.sync(cx);
    }

    /// The list's last read, or the one before it while the new key loads.
    pub fn result<'a>(&'a self, cx: &'a App) -> Option<&'a QueryResult> {
        #[cfg(test)]
        if let Some(result) = &self.test_result {
            return Some(result);
        }
        let current = self.list.as_ref().and_then(|(_, _, q)| q.read(cx).last());
        current.or_else(|| self.stale.as_ref().and_then(|q| q.read(cx).last()))
    }

    #[cfg(test)]
    pub(super) fn pages(&self) -> u32 {
        self.pages
    }

    pub(super) fn loading(&self, cx: &App) -> bool {
        self.list
            .as_ref()
            .is_some_and(|(_, _, q)| !q.read(cx).settled())
    }

    pub(super) fn list_error(&self, cx: &App) -> Option<String> {
        self.list
            .as_ref()
            .and_then(|(_, _, q)| q.read(cx).error().map(|e| e.message.clone()))
    }

    pub fn counts<'a>(&'a self, cx: &'a App) -> Option<&'a DocCounts> {
        self.counts.as_ref().and_then(|(_, _, q)| q.read(cx).last())
    }

    pub(super) fn projects(&self, cx: &App) -> Vec<ProjectView> {
        cx.try_global::<crate::services::Services>()
            .and_then(|s| s.projects(cx))
            .map(<[_]>::to_vec)
            .unwrap_or_default()
    }

    /// `resolveSyncProjectPath`: the opener's project, else the scope's (or the last one), else the first.
    fn sync_path(&self, cx: &App) -> Option<String> {
        let projects = self.projects(cx);
        let opener = self
            .from
            .as_ref()
            .filter(|f| projects.iter().any(|p| &p.path == *f));
        opener.cloned().or_else(|| {
            let key = self
                .search
                .project
                .as_ref()
                .or(self.memory.last_project.as_ref());
            key.and_then(|k| projects.iter().find(|p| &p.thoughts_project == k))
                .or(projects.first())
                .map(|p| p.path.clone())
        })
    }

    pub(super) fn project_label(&self, name: &str, cx: &App) -> String {
        self.projects(cx)
            .into_iter()
            .find(|p| p.thoughts_project == name)
            .map_or_else(|| name.to_string(), |p| p.mapped_name)
    }

    /// Assumed configured until the bootstrap lands, so "Set up thoughts" never flashes.
    pub(super) fn configured(&self, cx: &App) -> bool {
        let config = cx
            .try_global::<crate::services::Services>()
            .and_then(|s| s.bootstrap.read(cx).last().map(|b| &b.config));
        match config {
            None => true,
            Some(ConfigSummary::Ready { configured, .. }) => *configured,
            Some(_) => false,
        }
    }

    /// Unscoped, so an empty project keeps the nav and its scope picker.
    pub fn blank(&self, cx: &App) -> bool {
        !self.configured(cx) || self.totals.read(cx).last().is_some_and(|c| c.total == 0)
    }

    /// `resolveSyncProjectPath`: where the blank state's prompts start a workstream.
    pub(super) fn target_project(&self, cx: &App) -> Option<String> {
        let projects = self.projects(cx);
        let from = self
            .from
            .as_ref()
            .and_then(|f| projects.iter().find(|p| &p.path == f));
        let key = self
            .search
            .project
            .as_ref()
            .or(self.memory.last_project.as_ref());
        from.or_else(|| key.and_then(|k| projects.iter().find(|p| &p.thoughts_project == k)))
            .or(projects.first())
            .map(|p| p.path.clone())
    }

    pub(super) fn selected_doc<'a>(&'a self, cx: &'a App) -> Option<&'a DocMeta> {
        let id = self.selected.as_ref()?;
        self.result(cx)?.items.iter().find(|d| &d.id == id)
    }

    /// The doc's crumb comes from the loaded doc, so one opened outside the list still has it.
    /// `projects` is passed in: the title bar asks for this while the shell is mid-render, where
    /// reading `Navigation` back would panic.
    pub fn breadcrumb(&self, projects: &[ProjectView], cx: &App) -> Breadcrumb {
        let back = self.from.as_ref().and_then(|path| {
            projects
                .iter()
                .find(|p| &p.path == path)
                .map(|p| (p.path.clone(), p.mapped_name.clone()))
        });
        let loaded = self.shown().and_then(|d| d.read(cx).title(cx));
        Breadcrumb {
            back,
            boxed: self.search.library_box().label,
            doc: loaded.or_else(|| self.selected_doc(cx).map(doc_title)),
        }
    }

    pub(super) fn open(&mut self, popup: Popup, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = if self.popup == popup {
            Popup::None
        } else {
            popup
        };
        self.menu = None;
        if matches!(self.popup, Popup::Picker(_)) {
            self.picker_active = 0;
            self.picker_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            let focus = self.picker_input.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        }
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.popup = Popup::None;
        self.menu = None;
        cx.notify();
    }

    pub fn toggle_nav(&mut self, cx: &mut Context<Self>) {
        self.memory.nav_collapsed = !self.memory.nav_collapsed;
        self.persist(cx);
        cx.notify();
    }

    fn list_width(&self) -> f32 {
        self.memory.list_width.unwrap_or(LIST_W)
    }

    pub fn dump(&self, cx: &App) -> Value {
        let now = chrono::Local::now();
        let sort = self.search.sort;
        let grouped = self.search.grouped();
        let list = self.result(cx).map(|r| {
            let rows: Vec<Value> = r
                .items
                .iter()
                .map(|d| {
                    let stamp = super::model::row_stamp(d, sort);
                    json!({
                        "id": d.id,
                        "title": doc_title(d),
                        "unread": d.unread,
                        "from": super::model::from_label(d),
                        "project": d.project.as_ref().or(d.fm.project.as_ref()),
                        "time": super::model::mail_time(stamp, now),
                        "group": grouped.then(|| super::model::date_group(stamp.0, now)),
                        "type": d.fm.doc_type,
                        "status": d.fm.status,
                    })
                })
                .collect();
            json!({
                "title": self.search.library_box().label,
                "subtitle": super::list::subtitle(r),
                "total": r.total,
                "projects": r.projects,
                "unread": r.unread,
                "rows": rows,
            })
        });
        let counts = self.counts(cx).map(|c| {
            super::model::BOXES
                .iter()
                .map(|b| (b.key.to_string(), json!(b.count(c))))
                .collect::<serde_json::Map<_, _>>()
        });
        let f = &self.search.filters;
        json!({
            "scope": self.search.project,
            "box": self.search.library_box().key,
            "filters": { "type": f.doc_type, "status": f.status, "scope": f.scope, "author": f.author, "tag": f.tag },
            "q": self.search.q,
            "sort": sort.key(),
            "selected": self.selected,
            "pages": self.pages,
            "navCollapsed": self.memory.nav_collapsed,
            "pinned": self.memory.pinned,
            "blank": self.blank(cx),
            "counts": counts,
            "projects": self.nav_projects(cx).iter().map(|p| json!({
                "name": p.name, "label": p.label, "count": p.count, "pinned": self.memory.pinned.contains(&p.name),
            })).collect::<Vec<_>>(),
            "list": list,
            "menu": self.menu.as_ref().map(|m| json!({ "id": m.id, "unread": m.unread })),
            "picker": matches!(self.popup, Popup::Picker(_)).then(|| self.picker_dump(cx)),
            "filtersOpen": self.popup == Popup::Filters,
            "sortOpen": self.popup == Popup::Sort,
            "breadcrumb": self.breadcrumb(&self.projects(cx), cx).dump(),
            "detail": self.shown().map(|d| d.read(cx).dump(cx)),
            "sync": self.sync.read(cx).dump(cx),
            "prompt": self.pending.as_ref().map(Prompt::dump),
        })
    }

    fn on_drag_move(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some((start, width)) = self.drag {
            let next = (width + f32::from(x - start)).clamp(LIST_MIN, LIST_MAX);
            if Some(next) != self.memory.list_width {
                self.memory.list_width = Some(next);
                cx.notify();
            }
        }
    }

    fn separator(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let extent = Extent {
            size: self.list_width(),
            min: LIST_MIN,
            max: LIST_MAX,
            grows: 1.0,
        };
        let this = cx.weak_entity();
        let resize = move |next, _: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.memory.list_width = Some(next);
                this.persist(cx);
                cx.notify();
            });
        };
        tracked(
            "library-separator",
            splitter::keyed("library-separator", Axis::X, extent, resize, cx)
                .relative()
                .mx(zpx(-4.0))
                .h_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                        this.drag = Some((e.position.x, this.list_width()));
                        cx.stop_propagation();
                    }),
                ),
        )
    }

    /// The nav column, docked beside the list or, when narrow, inside the shell's drawer.
    pub(crate) fn nav_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        tracked(
            "library-nav",
            div()
                .relative()
                .flex_none()
                .w(zpx(NAV_W))
                .h_full()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(t.edge)
                .bg(t.panel)
                .child(self.render_nav(window, cx)),
        )
        .into_any_element()
    }

    /// `navShown` and `overlayNav`: a column beside the list, or — narrow — the nav the shell's
    /// Library drawer opens, which the page overlays above that drawer's scrim.
    fn nav_shown(&self, cx: &App) -> (bool, bool) {
        let Some(nav) = self.nav.upgrade() else {
            return (false, false);
        };
        let nav = nav.read(cx);
        match nav.narrow() {
            true => (nav.drawer == Some(Drawer::Library), true),
            false => (!self.memory.nav_collapsed, false),
        }
    }

    fn render_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (shown, overlay) = self.nav_shown(cx);
        let nav = shown.then(|| self.nav_panel(window, cx)).map(|panel| {
            match overlay {
                false => panel,
                // Deferred, so it paints and takes the press above the drawer's scrim.
                true => deferred(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .shadow_lg()
                        .occlude()
                        .child(panel),
                )
                .into_any_element(),
            }
        });
        let detail = tracked(
            "library-detail",
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_detail(cx)),
        );
        div()
            .id("library")
            .relative()
            .size_full()
            .flex()
            .min_h_0()
            .when(self.drag.is_some(), |el| {
                el.cursor_col_resize()
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        this.on_drag_move(e.position.x, cx)
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.drag = None;
                            this.persist(cx);
                        }),
                    )
            })
            .children(nav)
            .child(tracked(
                "library-list",
                div()
                    .relative()
                    .flex_none()
                    // `listWidth={narrow ? SIDE_PANEL_MIN : listWidth}`.
                    .w(zpx(if overlay {
                        SIDE_PANEL_MIN
                    } else {
                        self.list_width()
                    }))
                    .h_full()
                    .flex()
                    .flex_col()
                    .border_r_1()
                    .border_color(t.edge)
                    .child(self.render_list(window, cx)),
            ))
            // The overlay layout is the narrow one, where the list width is fixed.
            .when(!overlay, |el| el.child(self.separator(cx)))
            .child(detail)
            .children(self.render_row_menu(cx))
            .into_any_element()
    }

    /// The open doc, else `EmptyState "Select a document"`.
    fn render_detail(&self, cx: &App) -> AnyElement {
        if let Some(detail) = self.shown() {
            return detail.clone().into_any_element();
        }
        let t = tokens(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(zpx(8.0))
            .p(zpx(48.0))
            .child(tracked(
                "library-empty",
                div()
                    .relative()
                    .typed(Type::Title)
                    .text_color(t.ink)
                    .child("Select a document"),
            ))
            .into_any_element()
    }
}

impl Render for LibraryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = if self.blank(cx) {
            self.render_blank(cx)
        } else {
            self.render_frame(window, cx)
        };
        tracked(
            "library",
            div()
                .relative()
                .size_full()
                .key_context("Library")
                .on_action(cx.listener(|this, _: &Save, window, cx| {
                    if let Some((detail, _)) = &this.detail {
                        detail.update(cx, |d, cx| d.save(window, cx));
                    }
                }))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if this.drag.take().is_some() {
                        this.persist(cx);
                    }
                }))
                .child(page),
        )
    }
}

impl LibraryPage {
    pub(super) fn has_more(&self, cx: &App) -> bool {
        self.result(cx).is_some_and(|r| {
            (r.items.len() as u32) < r.total && r.items.len() as u32 >= PAGE * self.pages
        })
    }
}
