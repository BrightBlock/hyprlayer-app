//! `MessageList`, `MailRow`, `DocAvatar`, `ListFilterPopover` and the sort menu.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::Focusable as _;
use gpui::{
    anchored, deferred, div, list, AnyElement, App, Context, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ListState, MouseButton, MouseDownEvent, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window,
};
use gpui_component::input::Input;
use gpui_component::Sizable as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::docs::vocab::{DocScope, DocStatus, DocType};
use hyprlayer_core::index::{DocMeta, QueryResult};
use hyprlayer_ui::brand::mark;
use hyprlayer_ui::button::icon_button;
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::segmented::pick;
use hyprlayer_ui::select::{select, Choice};
use hyprlayer_ui::theme::{mode, tokens, Mode, Tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};

use super::model::{
    date_group, doc_title, from_label, initials, mail_time, plural, row_stamp, status_label,
    ticket_label, type_icon, type_label, Filters, Owns, Sort,
};
use super::page::{LibraryPage, Popup, RowMenu};
use super::{anchor_point, list_scroll_area, probe, spine};
use crate::list::{changed_span, reveal};
use crate::navigation::ShellServices;

pub(super) enum ListEntry {
    Error(String),
    Empty(Option<String>),
    DateHeader { name: &'static str, divided: bool },
    Doc { doc_idx: usize, divided: bool },
}

/// Hosts the virtualized `gpui::List` in its own view so `List::scroll`'s `cx.notify(current_view)`
/// repaints only the visible list rows instead of re-rendering `LibraryPage`.
pub(super) struct LibraryListView {
    page: WeakEntity<LibraryPage>,
    state: ListState,
    labels: Rc<HashMap<String, String>>,
    sort: Sort,
    gutter: bool,
}

impl LibraryListView {
    pub(super) fn new(page: WeakEntity<LibraryPage>, state: ListState) -> Self {
        Self {
            page,
            state,
            labels: Rc::new(HashMap::new()),
            sort: Sort::default(),
            gutter: false,
        }
    }
}

impl Render for LibraryListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let page = self.page.clone();
        let labels = self.labels.clone();
        let now = chrono::Local::now();
        let sort = self.sort;
        let scroller = list(self.state.clone(), move |ix, _window, cx| {
            let Some(entity) = page.upgrade() else {
                return div().into_any_element();
            };
            let t = tokens(cx);
            let this = entity.read(cx);
            let Some(entry) = this.list_entries.get(ix) else {
                return div().into_any_element();
            };
            #[cfg(test)]
            this.built_rows.set(this.built_rows.get() + 1);
            match entry {
                ListEntry::Error(message) => div()
                    .p(zpx(12.0))
                    .typed(Type::Ui)
                    .text_color(t.bad_ink)
                    .child(message.clone())
                    .into_any_element(),
                ListEntry::Empty(Some(name)) => div()
                    .px(zpx(16.0))
                    .py(zpx(24.0))
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(format!("no thoughts in {name} yet"))
                    .into_any_element(),
                ListEntry::Empty(None) => div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .p(zpx(48.0))
                    .typed(Type::Title)
                    .text_color(t.ink)
                    .child("Nothing here")
                    .into_any_element(),
                ListEntry::DateHeader { name, divided } => tracked(
                    format!("library-date:{name}"),
                    div()
                        .relative()
                        .when(*divided, |el| {
                            el.border_t_1().border_color(t.edge.opacity(0.6))
                        })
                        .bg(t.panel)
                        .px(zpx(14.0))
                        .pb(zpx(6.0))
                        .pt(zpx(10.0))
                        .typed(Type::UiSm)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.ink_dim)
                        .child(*name),
                )
                .into_any_element(),
                ListEntry::Doc { doc_idx, divided } => {
                    let Some(doc) = this.result(cx).and_then(|r| r.items.get(*doc_idx)) else {
                        return div().into_any_element();
                    };
                    let stamp = row_stamp(doc, sort);
                    let project = doc
                        .project
                        .as_ref()
                        .or(doc.fm.project.as_ref())
                        .map(|p| labels.get(p).cloned().unwrap_or_else(|| p.clone()));
                    this.mail_row(doc, project, mail_time(stamp, now), *divided, &page, cx)
                }
            }
        });
        let report_self = cx.weak_entity();
        let report_page = self.page.clone();
        let report = move |over: bool, cx: &mut App| {
            let _ = report_self.update(cx, |v, cx| {
                if v.gutter != over {
                    v.gutter = over;
                    cx.notify();
                }
            });
            let _ = report_page.update(cx, |p, _| {
                p.gutters[1] = over;
            });
        };
        list_scroll_area(scroller, &self.state, self.gutter, report, t)
    }
}

/// The header's "N across M projects · K new".
pub fn subtitle(r: &QueryResult) -> String {
    let new = if r.unread > 0 {
        format!(" · {} new", r.unread)
    } else {
        String::new()
    };
    format!("{} across {}{new}", r.total, plural(r.projects, "project"))
}

/// `DocAvatar`: initials on ink with the agent's mark as a badge, or the mark or type icon alone.
fn avatar(doc: &DocMeta, t: Tokens) -> AnyElement {
    let brand = doc
        .agent
        .as_ref()
        .map(|a| crate::format::harness_brand(a.harness.as_str()));
    let circle = || {
        div()
            .size(zpx(28.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
    };
    match doc.fm.author.as_deref().and_then(initials) {
        None => circle()
            .bg(t.panel_2)
            .text_color(t.ink_2)
            .child(match brand {
                Some(b) => mark(b, Size::Sm).into_any_element(),
                None => icon(type_icon(doc.fm.doc_type.as_deref()), Size::Sm).into_any_element(),
            })
            .into_any_element(),
        Some(letters) => div()
            .relative()
            .flex_none()
            .size(zpx(28.0))
            .child(
                circle()
                    .bg(t.ink)
                    .typed(Type::UiSm)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.panel)
                    .child(letters),
            )
            .children(brand.map(|b| {
                div()
                    .absolute()
                    .right(zpx(-6.0))
                    .bottom(zpx(-6.0))
                    .size(zpx(20.0))
                    .rounded_full()
                    .bg(t.panel)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size(zpx(16.0))
                            .rounded_full()
                            .bg(t.panel_2)
                            .text_color(t.ink_2)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(mark(b, Size::Xs)),
                    )
            }))
            .into_any_element(),
    }
}

/// `CHIP`.
fn chip(t: Tokens) -> gpui::Div {
    div()
        .h(zpx(20.0))
        .flex_none()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .rounded(zpx(3.0))
        .bg(t.panel_2)
        .px(zpx(6.0))
        .typed(Type::UiSm)
        .text_color(t.ink_dim)
}

/// `DocStatusPill`.
pub(crate) fn status_pill(status: &str, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let known = DocStatus::try_parse(status);
    // `--color-tag-draft-bg`: a 12% warn mix in dark, a literal in light.
    let draft = match mode(cx) {
        Mode::Dark => t.warn.opacity(0.12),
        Mode::Light => gpui::rgb(0xfff8e3).into(),
    };
    let (bg, ink) = match known {
        Some(DocStatus::Draft) => (draft, t.warn_ink),
        Some(DocStatus::Active) => (t.ok.opacity(0.1), t.diff_add),
        Some(DocStatus::Implemented) => (t.accent_soft, t.ink_2),
        _ => (t.panel_2, t.ink_4),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .rounded(zpx(3.0))
        .px(zpx(6.0))
        .py(zpx(2.0))
        .bg(bg)
        .typed(Type::UiSm)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(ink)
        .child(known.map_or_else(|| status.to_string(), |s| status_label(s).to_string()))
        .into_any_element()
}

/// `Field`: its label over the control.
pub(super) fn field(label: &'static str, control: impl IntoElement, t: Tokens) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .mb(zpx(4.0))
                .typed(Type::Ui)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.ink_dim)
                .child(label),
        )
        .child(control)
}

/// `MenuItem`.
fn menu_item(id: impl Into<SharedString>, t: Tokens) -> gpui::Stateful<gpui::Div> {
    let id: SharedString = id.into();
    div()
        .id(id)
        .relative()
        .w_full()
        .flex()
        .items_center()
        .gap(zpx(8.0))
        .rounded(zpx(3.0))
        .px(zpx(10.0))
        .py(zpx(6.0))
        .typed(Type::Body)
        .text_color(t.ink)
        .cursor_pointer()
        .hover(move |s| s.bg(t.panel_2))
}

/// The floating panel's chrome (`Popover`, `ContextMenu`).
fn panel(id: &'static str, cx: &App) -> gpui::Stateful<gpui::Div> {
    let t = tokens(cx);
    div()
        .id(id)
        .relative()
        .rounded(zpx(5.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel)
        .shadow(elevation::pop(cx))
        .occlude()
}

impl LibraryPage {
    fn open_doc(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close(cx);
        self.select(Some(id), window, cx);
    }

    /// `onListNavKeyDown`: the arrows move the selection; with none yet, the first arrow opens
    /// the top row.
    fn list_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if m.alt || m.control || m.platform || m.shift || self.popup != Popup::None {
            return;
        }
        let ids: Vec<String> = self.row_slots.iter().map(|(id, _)| id.clone()).collect();
        let Some(last) = ids.len().checked_sub(1) else {
            return;
        };
        let current = self
            .selected
            .as_ref()
            .and_then(|s| ids.iter().position(|i| i == s));
        let at = current.unwrap_or(0);
        let page = (f32::from(self.list_state.viewport_bounds().size.height) / 72.0)
            .floor()
            .max(2.0) as usize
            - 1;
        let to = match (e.keystroke.key.as_str(), current) {
            ("down" | "up", None) => 0,
            ("down", _) => at + 1,
            ("up", _) => at.saturating_sub(1),
            ("pagedown", _) => at + page,
            ("pageup", _) => at.saturating_sub(page),
            ("home", _) => 0,
            ("end", _) => last,
            _ => return,
        }
        .min(last);
        self.select(Some(ids[to].clone()), window, cx);
        reveal(&self.list_state, self.row_slots[to].1);
        if to + 3 >= ids.len() && self.has_more(cx) && !self.loading(cx) {
            self.next_page(cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// ArrowDown in the search field moves to the list.
    fn search_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &e.keystroke.modifiers;
        if e.keystroke.key != "down" || m.alt || m.control || m.platform || m.shift {
            return;
        }
        let Some((first, slot)) = self.row_slots.first().cloned() else {
            return;
        };
        if self.selected.is_none() {
            self.select(Some(first), window, cx);
            reveal(&self.list_state, slot);
        }
        self.list_focus.focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn row_menu(&mut self, doc: &DocMeta, e: &MouseDownEvent, cx: &mut Context<Self>) {
        self.popup = Popup::None;
        self.menu = Some(RowMenu {
            id: doc.id.clone(),
            unread: doc.unread,
            at: e.position,
        });
        cx.stop_propagation();
        cx.notify();
    }

    /// `MailRowMenu`'s one item; the lists re-read on the server's `DocStateChanged`.
    fn toggle_read(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        let services = cx.global::<ShellServices>().clone();
        if let Some(client) = services.connection.read(cx).client() {
            let call = async move |c: Arc<RpcClient>| {
                if menu.unread {
                    c.mark_doc_read(menu.id).await
                } else {
                    c.mark_doc_unread(menu.id).await
                }
            };
            let done = services.io.spawn(call(client));
            cx.spawn(async move |this, cx| {
                let _ = done.await;
                let _ = this.update(cx, |this, cx| this.invalidate(cx));
            })
            .detach();
        }
        cx.notify();
    }

    fn mail_row(
        &self,
        doc: &DocMeta,
        project: Option<String>,
        time: String,
        divided: bool,
        weak: &WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let t = tokens(cx);
        let selected = self.selected.as_ref() == Some(&doc.id);
        let from = from_label(doc);
        let related = doc.fm.related.len();
        let id = format!("library-row:{}", doc.id);
        let (open_id, menu_doc) = (doc.id.clone(), doc.clone());
        let (open_weak, menu_weak) = (weak.clone(), weak.clone());
        let line = div()
            .flex()
            .items_center()
            .gap(zpx(6.0))
            .when(doc.unread, |el| {
                el.child(div().flex_none().size(zpx(7.0)).rounded_full().bg(t.info))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Ui)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if from.is_some() { t.ink } else { t.ink_4 })
                    .child(from.unwrap_or_else(|| "Unknown author".into())),
            )
            .children(project.map(|p| {
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .typed(Type::Meta)
                    .text_color(t.ink_4)
                    .child(format!("· {p}"))
            }))
            .child(
                div()
                    .ml_auto()
                    .flex_none()
                    .pl(zpx(4.0))
                    .typed(Type::Meta)
                    .text_color(t.ink_4)
                    .child(time),
            );
        let chips = div()
            .mt(zpx(6.0))
            .flex()
            .gap(zpx(6.0))
            .overflow_hidden()
            .children(doc.fm.doc_type.as_ref().map(|ty| {
                chip(t)
                    .child(icon(type_icon(Some(ty)), Size::Xs))
                    .child(ty.to_lowercase())
            }))
            .children(doc.fm.status.as_deref().map(|s| status_pill(s, cx)))
            .children(
                doc.fm
                    .ticket
                    .as_deref()
                    .map(|ticket| chip(t).typed(Type::Meta).child(ticket_label(ticket))),
            )
            .when(related > 0, |el| {
                el.child(
                    chip(t)
                        .child(icon(Key::LinkDoc, Size::Xs))
                        .child(related.to_string()),
                )
            });
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .w_full()
                .flex()
                .gap(zpx(10.0))
                .px(zpx(14.0))
                .py(zpx(10.0))
                .cursor_pointer()
                .when(divided, |el| {
                    el.border_t_1().border_color(t.edge.opacity(0.6))
                })
                .map(|el| {
                    if selected {
                        el.bg(t.accent_soft).child(spine(t))
                    } else {
                        el.hover(move |s| s.bg(t.edge.opacity(0.5)))
                    }
                })
                .on_click(move |_, window, cx| {
                    let _ = open_weak.update(cx, |this, cx| {
                        this.list_focus.focus(window, cx);
                        this.open_doc(open_id.clone(), window, cx);
                    });
                })
                .on_mouse_down(MouseButton::Right, move |e: &MouseDownEvent, _, cx| {
                    let _ = menu_weak.update(cx, |this, cx| this.row_menu(&menu_doc, e, cx));
                })
                .child(avatar(doc, t))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(line)
                        .child(
                            div()
                                .mt(zpx(2.0))
                                .truncate()
                                .typed(Type::Body)
                                .font_weight(if doc.unread {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(t.ink)
                                .child(doc_title(doc)),
                        )
                        .when(!doc.excerpt.is_empty(), |el| {
                            el.child(
                                div()
                                    .mt(zpx(2.0))
                                    .line_clamp(2)
                                    .typed(Type::UiSm)
                                    .text_color(t.ink_dim)
                                    .child(doc.excerpt.clone()),
                            )
                        })
                        .child(chips),
                ),
        )
        .into_any_element()
    }

    /// `IconButton`, active while its popover is open; `dot` marks applied filters.
    fn header_button(
        &self,
        id: &'static str,
        key: Key,
        popup: Popup,
        dot: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let active = self.popup == popup || dot;
        tracked(
            id,
            icon_button(id, active, false, cx)
                .child(probe(&self.anchors, id, 0.0))
                .on_click(cx.listener(move |this, _, window, cx| this.open(popup, window, cx)))
                .child(icon(key, Size::Sm))
                .when(dot, |el| {
                    el.child(
                        div()
                            .absolute()
                            .right(zpx(6.0))
                            .top(zpx(6.0))
                            .size(zpx(6.0))
                            .rounded_full()
                            .bg(t.accent),
                    )
                }),
        )
        .into_any_element()
    }

    pub(super) fn render_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let now = chrono::Local::now();
        let filtered = self.search.filters.active();
        let result_summary = self.result(cx).map(|r| (subtitle(r), r.items.is_empty()));
        let header = tracked(
            "library-list-header",
            div()
                .relative()
                .flex_none()
                .h(zpx(52.0))
                .flex()
                .items_center()
                .gap(zpx(8.0))
                .px(zpx(14.0))
                .border_b_1()
                .border_color(t.edge)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(tracked(
                            "library-list-title",
                            div()
                                .relative()
                                .truncate()
                                .typed(Type::Title)
                                .text_color(t.ink)
                                .child(self.search.library_box().label),
                        ))
                        .children(result_summary.as_ref().map(|(sub, _)| {
                            tracked(
                                "library-list-subtitle",
                                div()
                                    .relative()
                                    .truncate()
                                    .typed(Type::Meta)
                                    .text_color(t.ink_4)
                                    .child(sub.clone()),
                            )
                        })),
                )
                .child(self.header_button(
                    "library-filter",
                    Key::Filter,
                    Popup::Filters,
                    filtered,
                    cx,
                ))
                .child(self.header_button("library-sort", Key::Sort, Popup::Sort, false, cx)),
        );
        let focused = self
            .search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let search = div()
            .flex_none()
            .px(zpx(14.0))
            .py(zpx(8.0))
            .border_b_1()
            .border_color(t.edge_2)
            .child(tracked(
                "library-search",
                div()
                    .relative()
                    .capture_key_down(cx.listener(Self::search_key))
                    .h(zpx(28.0))
                    .flex()
                    .items_center()
                    .pl(zpx(28.0))
                    .pr(zpx(2.0))
                    .rounded(zpx(3.0))
                    .border_1()
                    .border_color(if focused {
                        t.ink_dim.opacity(0.7)
                    } else {
                        t.edge
                    })
                    .bg(t.surface)
                    .child(
                        div()
                            .absolute()
                            .left(zpx(10.0))
                            .text_color(if focused { t.ink } else { t.ink_4 })
                            .child(icon(Key::Search, Size::Xs)),
                    )
                    .child(
                        Input::new(&self.search_input)
                            .appearance(false)
                            .bordered(false)
                            .small()
                            .p_0()
                            .typed(Type::Ui),
                    ),
            ));
        let grouped = self.search.grouped();
        let sort = self.search.sort;
        let labels: Rc<HashMap<String, String>> = Rc::new(
            self.projects(cx)
                .into_iter()
                .map(|p| (p.thoughts_project, p.mapped_name))
                .collect(),
        );
        let label = |name: &str| {
            labels
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.to_string())
        };
        let mut entries: Vec<ListEntry> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        let mut slots: Vec<(String, usize)> = Vec::new();
        if let Some(message) = self.list_error(cx) {
            keys.push(format!("err:{message}"));
            entries.push(ListEntry::Error(message));
        }
        if result_summary.as_ref().is_some_and(|(_, empty)| *empty) {
            let project = self
                .search
                .project
                .as_ref()
                .filter(|_| !self.search.narrowed())
                .map(|p| label(p));
            keys.push(format!("empty:{}", project.as_deref().unwrap_or("")));
            entries.push(ListEntry::Empty(project));
        }
        let mut last_group = None;
        let mut first = true;
        if let Some(result) = self.result(cx) {
            for (doc_idx, doc) in result.items.iter().enumerate() {
                let stamp = row_stamp(doc, sort);
                let group = grouped.then(|| date_group(stamp.0, now));
                if group.is_some() && group != last_group {
                    let name = group.unwrap_or_default();
                    keys.push(format!("date:{name}:{first}"));
                    entries.push(ListEntry::DateHeader {
                        name,
                        divided: !first,
                    });
                    first = false;
                }
                last_group = group;
                slots.push((doc.id.clone(), entries.len()));
                keys.push(format!("doc:{}:{}:{first}", doc.id, doc.excerpt.len()));
                entries.push(ListEntry::Doc {
                    doc_idx,
                    divided: !first,
                });
                first = false;
            }
        }
        if let Some((range, count)) = changed_span(&self.list_keys, &keys) {
            if self.list_keys.is_empty() {
                self.list_state
                    .reset_with_uniform_height(keys.len(), gpui::px(88.0));
            } else {
                self.list_state.splice(range, count);
            }
        }
        self.list_entries = entries;
        self.list_keys = keys;
        self.row_slots = slots;
        // Arriving puts the arrow keys on the list, unless a field already has focus.
        if !self.arrived && !self.row_slots.is_empty() {
            self.arrived = true;
            let typing = [&self.search_input, &self.picker_input, &self.tag_input]
                .iter()
                .any(|i| i.read(cx).focus_handle(cx).is_focused(window));
            if !typing {
                let focus = self.list_focus.clone();
                window.defer(cx, move |window, cx| focus.focus(window, cx));
            }
        }
        let view = self.list_state.viewport_bounds().size.height;
        let max = self.list_state.max_offset_for_scrollbar().y;
        if view > gpui::px(0.0)
            && !self.list_entries.is_empty()
            && self.has_more(cx)
            && !self.loading(cx)
            && max <= gpui::px(0.5)
        {
            cx.defer_in(window, |this, _, cx| this.next_page(cx));
        }
        self.list_view.update(cx, |v, _| {
            v.labels = labels;
            v.sort = sort;
            v.gutter = self.gutters[1];
        });
        div()
            .id("library-list-column")
            .track_focus(&self.list_focus)
            .on_key_down(cx.listener(Self::list_key))
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(t.panel)
            .child(header)
            .child(search)
            .child(self.list_view.clone())
            .children(self.render_filters(cx))
            .children(self.render_sort(cx))
            .into_any_element()
    }

    fn render_filters(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.popup != Popup::Filters {
            return None;
        }
        let at = anchor_point(&self.anchors, "library-filter", true)?;
        let t = tokens(cx);
        let owns = self.search.library_box().owns;
        let f = self.search.filters.clone();
        let authors = self
            .counts(cx)
            .map(|c| c.authors.clone())
            .unwrap_or_default();
        let weak = cx.weak_entity();
        let set = |change: fn(&mut Filters, Option<String>)| {
            let weak = weak.clone();
            pick(move |v, _, cx| {
                let value = (!v.is_empty()).then(|| v.to_string());
                let _ = weak.update(cx, |this, cx| {
                    this.update(cx, |s| change(&mut s.filters, value))
                });
            })
        };
        let menus = self.menus.clone();
        let dropdown = |id: &'static str,
                        value: &Option<String>,
                        all: &str,
                        choices: Vec<Choice>,
                        on,
                        cx: &App| {
            select(
                id,
                value.as_deref().unwrap_or(""),
                [Choice::new("", all)].into_iter().chain(choices).collect(),
                false,
                &menus,
                on,
                cx,
            )
            .w_full()
        };
        let type_field = (!matches!(owns, Owns::Type(_))).then(|| {
            let choices = DocType::ALL
                .iter()
                .map(|d| Choice::new(d.as_str(), type_label(*d)))
                .collect();
            field(
                "Type",
                dropdown(
                    "library-filter-type",
                    &f.doc_type,
                    "All types",
                    choices,
                    set(|f, v| f.doc_type = v),
                    cx,
                ),
                t,
            )
        });
        let status_field = (!matches!(owns, Owns::Status(_))).then(|| {
            let choices = DocStatus::ALL
                .iter()
                .map(|s| Choice::new(s.as_str(), status_label(*s)))
                .collect();
            field(
                "Status",
                dropdown(
                    "library-filter-status",
                    &f.status,
                    "All statuses",
                    choices,
                    set(|f, v| f.status = v),
                    cx,
                ),
                t,
            )
        });
        let scopes = DocScope::ALL
            .iter()
            .map(|s| {
                let label = match s {
                    DocScope::User => "User",
                    DocScope::Shared => "Shared",
                    DocScope::Global => "Global",
                };
                Choice::new(s.as_str(), label)
            })
            .collect();
        let author_choices = authors
            .iter()
            .map(|a| Choice::new(a.name.clone(), a.name.clone()))
            .collect();
        let clear_enabled = f.active();
        let body = panel("library-filters", cx)
            .w(zpx(256.0))
            .max_h(zpx(384.0))
            .overflow_y_scroll()
            .p(zpx(12.0))
            .flex()
            .flex_col()
            .gap(zpx(10.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.menus.read(cx).open.is_none() {
                    this.close(cx);
                }
            }))
            .children(type_field)
            .children(status_field)
            .child(field(
                "Scope",
                dropdown(
                    "library-filter-scope",
                    &f.scope,
                    "All scopes",
                    scopes,
                    set(|f, v| f.scope = v),
                    cx,
                ),
                t,
            ))
            .child(field(
                "Author",
                dropdown(
                    "library-filter-author",
                    &f.author,
                    "All authors",
                    author_choices,
                    set(|f, v| f.author = v),
                    cx,
                ),
                t,
            ))
            .child(field(
                "Tag",
                tracked(
                    "library-filter-tag",
                    div()
                        .relative()
                        .h(zpx(32.0))
                        .flex()
                        .items_center()
                        .px(zpx(2.0))
                        .rounded(zpx(3.0))
                        .border_1()
                        .border_color(t.edge)
                        .bg(t.panel_2)
                        .child(
                            Input::new(&self.tag_input)
                                .appearance(false)
                                .bordered(false)
                                .small()
                                .typed(Type::Body),
                        ),
                ),
                t,
            ))
            .child(tracked(
                "library-filters-clear",
                hyprlayer_ui::button::sm(hyprlayer_ui::button::button(
                    "library-filters-clear",
                    "Clear filters",
                    hyprlayer_ui::button::Variant::Ghost,
                    cx,
                ))
                .w_full()
                .when(!clear_enabled, |el| el.opacity(0.5).cursor_default())
                .when(clear_enabled, |el| {
                    el.on_click(cx.listener(|this, _, window, cx| {
                        this.tag_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        this.update(cx, |s| s.filters = Filters::default());
                    }))
                }),
            ));
        Some(floating(
            at,
            gpui::Anchor::TopRight,
            tracked("library-filters", body),
        ))
    }

    fn render_sort(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.popup != Popup::Sort {
            return None;
        }
        let at = anchor_point(&self.anchors, "library-sort", true)?;
        let t = tokens(cx);
        let current = self.search.sort;
        let items: Vec<AnyElement> = Sort::ALL
            .iter()
            .map(|&(sort, label)| {
                let id = format!("library-sort:{}", sort.key());
                let on = sort == current;
                tracked(
                    id.clone(),
                    menu_item(id, t)
                        .text_color(if on { t.ink } else { t.ink_dim })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update(cx, |s| s.sort = sort);
                            this.close(cx);
                        }))
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        .when(on, |el| {
                            el.child(div().ml_auto().child(icon(Key::Check, Size::Sm)))
                        }),
                )
                .into_any_element()
            })
            .collect();
        let body = panel("library-sort-menu", cx)
            .min_w(zpx(160.0))
            .p(zpx(4.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close(cx)))
            .children(items);
        Some(floating(
            at,
            gpui::Anchor::TopRight,
            tracked("library-sort-menu", body),
        ))
    }

    pub(super) fn render_row_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.clone()?;
        let t = tokens(cx);
        let label = if menu.unread {
            "Mark as read"
        } else {
            "Mark as unread"
        };
        let body = panel("library-menu", cx)
            .min_w(zpx(176.0))
            .p(zpx(4.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close(cx)))
            .child(tracked(
                "library-menu:read",
                menu_item("library-menu:read", t)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_read(cx)))
                    .child(label),
            ));
        Some(floating(
            menu.at,
            gpui::Anchor::TopLeft,
            tracked("library-menu", body),
        ))
    }
}

fn floating(
    at: gpui::Point<gpui::Pixels>,
    corner: gpui::Anchor,
    body: impl IntoElement,
) -> AnyElement {
    deferred(
        anchored()
            .anchor(corner)
            .position(at)
            .snap_to_window_with_margin(gpui::px(8.0))
            .child(body),
    )
    .with_priority(1)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        point, px, AppContext as _, Entity, Modifiers, Render, ScrollDelta, ScrollEvent,
        TestAppContext,
    };
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::docs::frontmatter::Frontmatter;
    use hyprlayer_core::index::Area;
    use hyprlayer_ui::theme;
    use hyprlayer_ui::track::Tracker;

    use crate::connection::Connection;
    use crate::features::library::model::Memory;
    use crate::io::Io;

    struct ListHost(Entity<LibraryPage>);

    impl Render for ListHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let body = self.0.update(cx, |p, cx| p.render_list(window, cx));
            div().w(px(360.)).h(px(600.)).flex().flex_col().child(body)
        }
    }

    fn make_docs(n: usize) -> QueryResult {
        let items = (0..n)
            .map(|i| DocMeta {
                id: format!("doc-{i:03}"),
                rel_path: format!("thoughts/shared/doc-{i:03}.md"),
                project: Some("demo".into()),
                area: Area::Shared,
                scope: "shared".into(),
                profile: None,
                backend: "git".into(),
                fm: Frontmatter {
                    title: Some(format!("Document {i}")),
                    doc_type: Some("note".into()),
                    status: Some("active".into()),
                    author: Some("alice".into()),
                    ..Frontmatter::default()
                },
                fm_warnings: Vec::new(),
                excerpt: if i % 2 == 0 {
                    format!("Summary excerpt for document {i} spanning a bit of text")
                } else {
                    String::new()
                },
                mtime_ms: 1_760_000_000_000.0 - (i as f64) * 60_000.0,
                size_bytes: 256.0,
                unread: i < 5,
                agent: None,
            })
            .collect();
        QueryResult {
            items,
            total: (n + 50) as u32,
            projects: 1,
            unread: 5,
        }
    }

    #[gpui::test]
    fn library_list_virtualizes_500_docs_and_scroll_does_not_rerender_above_threshold(
        cx: &mut TestAppContext,
    ) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hl-library-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            cx.set_global(ShellServices {
                nav: WeakEntity::new_invalid(),
                connection,
                io,
            });
        });

        let notifies = Rc::new(std::cell::Cell::new(0usize));
        let (host, cx) = cx.add_window_view(|window, cx| {
            let p = cx.new(|cx| {
                LibraryPage::new(WeakEntity::new_invalid(), Memory::default(), window, cx)
            });
            p.update(cx, |p, _| {
                p.test_result = Some(make_docs(500));
            });
            let n = notifies.clone();
            cx.observe(&p, move |_, _, _| n.set(n.get() + 1)).detach();
            ListHost(p)
        });
        let page = host.read_with(cx, |h, _| h.0.clone());

        cx.update(|_, cx| Tracker::clear(cx));
        page.update(cx, |p, _| {
            p.built_rows.set(0);
        });
        host.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();

        let built = page.read_with(cx, |p, _| p.built_rows.get());
        assert!(
            built > 0 && built < 40,
            "expected only visible + overdraw rows for 500 docs, got {built}"
        );
        let dumped = page.read_with(cx, |p, cx| {
            p.dump(cx)["list"]["rows"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0)
        });
        assert_eq!(dumped, 500, "dump() must enumerate all 500 docs");
        assert_eq!(page.read_with(cx, |p, _| p.pages()), 1);
        cx.update(|_, cx| {
            assert!(Tracker::find(cx, "library-row:doc-000").is_some());
            assert!(Tracker::find(cx, "library-row:doc-499").is_none());
        });

        // Normal scrolling moves the list without notifying LibraryPage or fetching page 2.
        notifies.set(0);
        let offset_before =
            page.read_with(cx, |p, _| p.list_state.scroll_px_offset_for_scrollbar().y);
        for _ in 0..3 {
            cx.simulate_event(ScrollEvent {
                position: point(px(180.), px(300.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
                modifiers: Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                ..ScrollEvent::default()
            });
            cx.run_until_parked();
        }
        let offset_after =
            page.read_with(cx, |p, _| p.list_state.scroll_px_offset_for_scrollbar().y);
        assert!(
            offset_after < offset_before,
            "expected scroll wheel to move list offset ({offset_before:?} -> {offset_after:?})"
        );
        assert_eq!(
            notifies.get(),
            0,
            "normal scroll must not call cx.notify() on LibraryPage"
        );
        assert_eq!(page.read_with(cx, |p, _| p.pages()), 1);

        // Scrolling to the end crosses the infinite-scroll threshold and advances pages.
        page.update(cx, |p, _| {
            reveal(&p.list_state, p.list_entries.len() - 8);
        });
        host.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        cx.simulate_event(ScrollEvent {
            position: point(px(180.), px(300.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-1000.))),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
        assert_eq!(
            page.read_with(cx, |p, _| p.pages()),
            2,
            "scrolling past the infinite-scroll threshold should advance pages"
        );
        assert!(
            notifies.get() > 0,
            "advancing pages at the threshold should notify LibraryPage"
        );
    }

    fn setup_library(
        docs: QueryResult,
        cx: &mut TestAppContext,
    ) -> (
        Entity<LibraryPage>,
        Entity<ListHost>,
        &mut gpui::VisualTestContext,
    ) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(100);
        let dir = std::env::temp_dir().join(format!(
            "hl-library-key-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);
        cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            cx.set_global(ShellServices {
                nav: WeakEntity::new_invalid(),
                connection,
                io,
            });
        });
        let (host, vcx) = cx.add_window_view(|window, cx| {
            let p = cx.new(|cx| {
                LibraryPage::new(WeakEntity::new_invalid(), Memory::default(), window, cx)
            });
            p.update(cx, |p, _| {
                p.test_result = Some(docs);
            });
            ListHost(p)
        });
        let page = host.read_with(vcx, |h, _| h.0.clone());
        host.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        (page, host, vcx)
    }

    #[gpui::test]
    fn keyboard_end_loads_next_page(cx: &mut TestAppContext) {
        let (page, _host, cx) = setup_library(make_docs(500), cx);
        assert_eq!(page.read_with(cx, |p, _| p.pages()), 1);

        cx.update(|window, cx| {
            let focus = page.read(cx).list_focus.clone();
            focus.focus(window, cx);
        });
        cx.simulate_keystrokes("end");
        cx.run_until_parked();

        assert_eq!(
            page.read_with(cx, |p, _| p.pages()),
            2,
            "pressing End on page 1 must load page 2"
        );
    }

    #[gpui::test]
    fn keyboard_arrow_down_loads_next_page(cx: &mut TestAppContext) {
        let (page, _host, cx) = setup_library(make_docs(500), cx);
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.selected = Some("doc-495".into());
                p.list_focus.focus(window, cx);
            });
        });
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(
            page.read_with(cx, |p, _| p.pages()),
            1,
            "ArrowDown above the threshold should stay on page 1"
        );
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(
            page.read_with(cx, |p, _| p.pages()),
            2,
            "ArrowDown reaching the end must load page 2"
        );
    }

    #[gpui::test]
    fn keyboard_page_down_loads_next_page(cx: &mut TestAppContext) {
        let (page, _host, cx) = setup_library(make_docs(500), cx);
        cx.update(|window, cx| {
            page.update(cx, |p, cx| {
                p.selected = Some("doc-493".into());
                p.list_focus.focus(window, cx);
            });
        });
        cx.simulate_keystrokes("pagedown");
        cx.run_until_parked();
        assert_eq!(
            page.read_with(cx, |p, _| p.pages()),
            2,
            "PageDown reaching the end must load page 2"
        );
    }
}
