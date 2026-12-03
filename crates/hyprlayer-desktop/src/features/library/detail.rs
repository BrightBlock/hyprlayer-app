//! `DocDetail`: a doc read as rendered Markdown or edited in the shared `TextEditor`, its header,
//! its save and reveal notes, and the rail (`DocRail`). Body and frontmatter save as one.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, point, relative, AnyElement, App, AppContext as _, Bounds, Context, Entity, EventEmitter,
    FontWeight, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
};
use gpui_component::input::{Escape as InputEscape, Position};
use gpui_component::text::TextViewState;
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_client::hosts::Target;
use hyprlayer_core::CoreError;
use hyprlayer_ui::button::{web_button, Look as ButtonLook, Scale};
use hyprlayer_ui::editor::Look;
use hyprlayer_ui::icon::{icon, spinner, Key, Size};
use hyprlayer_ui::note::{dismissible, error_note};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value as Json};

use super::draft::{Field, FmEdit, Value};
use super::model::{doc_title, Memory};
use super::outline::{outline, Outline};
use super::page::{query, LibraryPage};
use super::properties::Props;
use super::related::Related;
use super::{probe, scroll_area, Anchors, Doc};
use crate::error::UiError;
use crate::events::Topic;
use crate::features::files::editor::{self, save_status, Edited, Head, TextEditor};
use crate::features::files::{rpc, Save};
use crate::navigation::Services;
use crate::query::{fetch, Query};

pub const RAIL_W: f32 = 300.0;
pub const RAIL_MIN: f32 = 220.0;
pub const RAIL_MAX: f32 = 420.0;
const COLUMN_NARROW: f32 = 600.0;
const HEADINGS_DEBOUNCE: Duration = Duration::from_millis(150);
/// `contentsNav.ts`'s `SCROLL_MARGIN`.
const SCROLL_MARGIN: f32 = 16.0;
/// The edit toggles: a press on one mustn't end editing before its click flips it.
const TOGGLES: [&str; 2] = ["doc-edit", "doc-rail-edit"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Read,
    Edit,
}

pub enum DetailEvent {
    /// The first read landed or failed, so the page can swap this doc in.
    Ready,
    Saved,
    SaveFailed,
}

impl EventEmitter<DetailEvent> for DocDetail {}

pub struct DocDetail {
    pub id: String,
    pub(super) page: WeakEntity<LibraryPage>,
    pub(super) services: Services,
    pub(super) editor: Entity<TextEditor>,
    pub mode: Mode,
    pub(super) fm: FmEdit,
    preview: Entity<TextViewState>,
    /// The body the preview shows, and its outline.
    shown: String,
    pub(super) outline: Outline,
    edits: u64,
    pub(super) active: Option<usize>,
    scroll: ScrollHandle,
    gutter: bool,
    /// Contents' and Properties' scrollers, and whether each overflowed last frame.
    pub(super) rail_scroll: [ScrollHandle; 2],
    pub(super) rail_gutters: [bool; 2],
    pub(super) props: Props,
    pub(super) related: Related,
    pub(super) web_url: Entity<Query<String, Option<String>>>,
    reveal_error: Option<UiError>,
    revealed: Option<String>,
    ready: bool,
    read_decided: bool,
    pub(super) anchors: Anchors,
    pub(super) drag: Option<(Pixels, f32)>,
    _subscriptions: Vec<Subscription>,
}

impl DocDetail {
    pub fn new(
        id: String,
        page: WeakEntity<LibraryPage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let services = cx.global::<Services>().clone();
        let source = Rc::new(Doc { id: id.clone() });
        let editor = cx
            .new(|cx| TextEditor::new(source, services.clone(), None, window, cx).without_stash());
        let preview = cx.new(|cx| TextViewState::markdown("", cx));
        let web_url = query(
            id.clone(),
            &[Topic::Docs],
            fetch(|c: Arc<RpcClient>, id: String| async move { c.doc_web_url(id).await }),
            cx,
        );
        let subscriptions = vec![
            cx.subscribe_in(&editor, window, Self::on_edited),
            cx.observe(&editor, Self::on_editor),
        ];
        Self {
            id,
            page,
            services,
            editor,
            mode: Mode::Read,
            fm: FmEdit::default(),
            preview,
            shown: String::new(),
            outline: Outline::default(),
            edits: 0,
            active: None,
            scroll: ScrollHandle::new(),
            gutter: false,
            rail_scroll: [ScrollHandle::new(), ScrollHandle::new()],
            rail_gutters: [false; 2],
            props: Props::default(),
            related: Related::default(),
            web_url,
            reveal_error: None,
            revealed: None,
            ready: false,
            read_decided: false,
            anchors: Anchors::default(),
            drag: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn head(&self, cx: &App) -> Option<Arc<Head>> {
        self.editor.read(cx).base().and_then(|b| b.head.clone())
    }

    pub fn title(&self, cx: &App) -> Option<String> {
        self.head(cx).map(|h| doc_title(&h.meta))
    }

    pub fn loaded(&self, cx: &App) -> bool {
        self.editor.read(cx).base().is_some()
    }

    pub fn dirty(&self, cx: &App) -> bool {
        self.editor.read(cx).is_dirty()
    }

    pub fn saving(&self, cx: &App) -> bool {
        self.editor.read(cx).saving()
    }

    pub fn web_url<'a>(&self, cx: &'a App) -> Option<&'a str> {
        self.web_url.read(cx).last().and_then(|u| u.as_deref())
    }

    pub(super) fn memory(&self, cx: &App) -> Memory {
        self.page
            .upgrade()
            .map(|p| p.read(cx).memory.clone())
            .unwrap_or_default()
    }

    pub(super) fn remember(&self, cx: &mut App, change: impl FnOnce(&mut Memory)) {
        self.change_memory(true, cx, change);
    }

    /// `persist` false while a drag is under way; its mouse-up saves.
    fn change_memory(&self, persist: bool, cx: &mut App, change: impl FnOnce(&mut Memory)) {
        if let Some(page) = self.page.upgrade() {
            page.update(cx, |p, cx| {
                change(&mut p.memory);
                if persist {
                    p.persist(cx);
                }
            });
        }
    }

    fn on_editor(&mut self, _: Entity<TextEditor>, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        if !self.ready && (editor.base().is_some() || editor.error().is_some()) {
            self.ready = true;
            cx.emit(DetailEvent::Ready);
        }
        if self.mode == Mode::Edit {
            self.edits += 1;
            let edits = self.edits;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(HEADINGS_DEBOUNCE).await;
                let _ = this.update(cx, |this, cx| {
                    // Recomputed even when the buffer is back to `shown`, or a deleted heading lingers.
                    if this.edits == edits && this.mode == Mode::Edit {
                        this.outline = outline(&this.editor.read(cx).text(cx));
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn on_edited(
        &mut self,
        _: &Entity<TextEditor>,
        event: &Edited,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            Edited::Opened => {
                self.show_body(cx);
                self.decide_read(cx);
            }
            Edited::Replaced => {
                self.fm = FmEdit::default();
                self.sync_inputs(window, cx);
                self.show_body(cx);
            }
            Edited::Saved => {
                if self.editor.read(cx).beside().is_none() {
                    self.fm = FmEdit::default();
                    self.sync_inputs(window, cx);
                } else {
                    self.push_beside(cx);
                }
                if self.mode == Mode::Read {
                    self.show_body(cx);
                }
                cx.emit(DetailEvent::Saved);
            }
            Edited::SaveFailed => cx.emit(DetailEvent::SaveFailed),
        }
        cx.notify();
    }

    /// Decided once per open, on the read data, so a later "Mark as unread" on the open doc sticks.
    fn decide_read(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.read_decided, true) {
            return;
        }
        let unread = self.head(cx).is_some_and(|h| h.meta.unread);
        let client = self.services.connection.read(cx).client();
        if let Some(client) = client.filter(|_| unread) {
            let id = self.id.clone();
            // The lists re-read on the server's `DocStateChanged`.
            drop(
                self.services
                    .io
                    .spawn(async move { client.mark_doc_read(id).await }),
            );
        }
    }

    /// The preview and contents follow the buffer.
    fn show_body(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text(cx);
        if text != self.shown {
            self.preview.update(cx, |p, cx| p.set_text(&text, cx));
            self.outline = outline(&text);
            self.shown = text;
        }
    }

    pub(super) fn set_field(&mut self, field: Field, next: Value, cx: &mut Context<Self>) {
        let (Some(head), FmEdit::Fields(draft)) = (self.head(cx), &mut self.fm) else {
            return;
        };
        draft.set(&head, field, next);
        self.push_beside(cx);
    }

    pub(super) fn field(&self, field: Field, cx: &App) -> Value {
        match (self.head(cx), &self.fm) {
            (Some(head), FmEdit::Fields(draft)) => draft.value(&head, field),
            (Some(head), FmEdit::Raw(_)) => field.file_value(&head),
            (None, _) => Value::Str(String::new()),
        }
    }

    pub(super) fn set_raw(
        &mut self,
        raw: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fm = raw.map_or_else(FmEdit::default, FmEdit::Raw);
        self.sync_inputs(window, cx);
        self.push_beside(cx);
    }

    pub(super) fn set_raw_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.fm = FmEdit::Raw(text);
        self.push_beside(cx);
    }

    fn push_beside(&mut self, cx: &mut Context<Self>) {
        let edit = self.head(cx).and_then(|h| self.fm.pending(&h));
        self.editor.update(cx, |e, cx| e.set_beside(edit, cx));
        cx.notify();
    }

    pub(super) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.save(window, cx));
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.reload(window, cx));
    }

    pub(super) fn toggle_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Read => self.enter_edit(window, cx),
            Mode::Edit => self.exit_edit(cx),
        }
    }

    fn enter_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.editor.read(cx).state().cloned() else {
            return;
        };
        self.mode = Mode::Edit;
        state.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            self.remember(cx, |_| {});
            cx.notify();
        }
    }

    fn exit_edit(&mut self, cx: &mut Context<Self>) {
        if self.mode == Mode::Edit {
            self.mode = Mode::Read;
            self.show_body(cx);
            cx.notify();
        }
    }

    /// `jumpToHeading` / `jumpToElement`: the heading to the top of the scroller.
    pub(super) fn jump(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(heading) = self.outline.contents().nth(index).cloned() else {
            return;
        };
        self.active = Some(index);
        match self.mode {
            Mode::Edit => {
                if let Some(state) = self.editor.read(cx).state().cloned() {
                    state.update(cx, |s, cx| {
                        s.set_cursor_position(Position::new(heading.line as u32, 0), window, cx)
                    });
                }
            }
            Mode::Read => self.preview.update(cx, |p, cx| {
                if let Some(range) = p.rendered_text().range_for_source(heading.text.clone()) {
                    let _ = p.reveal_range(range, cx);
                }
            }),
        }
        cx.notify();
    }

    /// `revealDoc`: the server resolves the path, the OS shows it; a remote host's disk isn't here.
    fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.services.connection.read(cx).target().clone();
        if let Target::Remote(host) = target {
            self.reveal_error = Some(UiError::from(AppError::from(
                CoreError::RemoteUnsupported {
                    action: "Reveal in file manager".into(),
                    host: host.label.clone(),
                },
            )));
            cx.notify();
            return;
        }
        let id = self.id.clone();
        rpc(
            self,
            &self.services.clone(),
            move |c| async move { c.resolve_doc_path(id).await },
            |this, result, _, cx| {
                match result {
                    Ok(path) => {
                        cx.reveal_path(&PathBuf::from(&path));
                        this.revealed = Some(path);
                        this.reveal_error = None;
                    }
                    Err(e) => this.reveal_error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// Below the scroller's top by `SCROLL_MARGIN`.
    fn reveal_handler(&self) -> impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static {
        let handle = self.scroll.clone();
        move |line, window, _| {
            let view = handle.bounds();
            let margin = zpx(SCROLL_MARGIN).to_pixels(window.rem_size());
            let max = handle.max_offset().y;
            let offset = handle.offset();
            let y = (offset.y - (line.top() - view.top()) + margin).clamp(-max, gpui::px(0.0));
            handle.set_offset(point(offset.x, y));
        }
    }

    fn header(&self, memory: &Memory, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let rel = self
            .head(cx)
            .map(|h| h.meta.rel_path.clone())
            .unwrap_or_default();
        let narrow = memory.doc_narrow;
        let width = |value: &'static str, label: &'static str, on: bool| {
            let id: SharedString = format!("doc-width:{value}").into();
            tracked(
                id.clone(),
                div()
                    .id(id)
                    .relative()
                    .h(zpx(20.0))
                    // `px-2` less the border that stands in for `ring-inset`.
                    .px(zpx(7.0))
                    .flex()
                    .items_center()
                    .rounded(zpx(2.0))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .typed(Type::Ui)
                    .cursor_pointer()
                    .map(|el| {
                        // `ring-inset`: a border on both, so the pick doesn't widen.
                        if on {
                            el.bg(t.accent_soft)
                                .border_color(t.edge)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.ink)
                        } else {
                            el.font_weight(FontWeight::MEDIUM)
                                .text_color(t.ink_dim)
                                .hover(move |s| s.text_color(t.ink))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.remember(cx, |m| m.doc_narrow = value == "narrow");
                        cx.notify();
                    }))
                    .child(label),
            )
        };
        let widths = div()
            .flex()
            .items_center()
            .gap(zpx(2.0))
            .p(zpx(2.0))
            .rounded(zpx(3.0))
            .border_1()
            .border_color(t.edge)
            .bg(t.panel_2)
            .child(width("narrow", "Narrow", narrow))
            .child(width("wide", "Wide", !narrow));
        let reveal = tracked(
            "doc-reveal",
            div()
                .id("doc-reveal")
                .relative()
                .size(zpx(28.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(zpx(6.0))
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                .on_click(cx.listener(|this, _, window, cx| this.reveal(window, cx)))
                .child(icon(Key::Folder, Size::Md)),
        );
        div()
            .h(zpx(44.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(zpx(12.0))
            .px(zpx(24.0))
            .border_b_1()
            .border_color(t.edge)
            .bg(t.panel)
            .child(
                div().min_w_0().flex().items_center().gap(zpx(8.0)).child(
                    tracked("doc-path", div().relative().min_w_0().truncate())
                        .typed(Type::Meta)
                        .text_color(t.ink_dim)
                        .child(rel),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .child(widths)
                    .child(reveal)
                    .when(memory.rail_hidden, |el| {
                        let (status, edit, save) = self.save_controls("doc", cx);
                        el.child(edit).children(status).child(save)
                    }),
            )
            .into_any_element()
    }

    /// The status, Edit or Done, and Save, for the header (`doc`) or the rail (`doc-rail`).
    pub(super) fn save_controls(
        &self,
        prefix: &str,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, AnyElement, AnyElement) {
        let t = tokens(cx);
        let editor = self.editor.read(cx);
        let (dirty, saving, status) = (editor.is_dirty(), editor.saving(), editor.status());
        let edit_id: SharedString = format!("{prefix}-edit").into();
        let save_id: SharedString = format!("{prefix}-save").into();
        let label = if self.mode == Mode::Edit {
            "Done"
        } else {
            "Edit"
        };
        let edit = div()
            .relative()
            .child(probe(
                &self.anchors,
                if prefix == "doc" {
                    TOGGLES[0]
                } else {
                    TOGGLES[1]
                },
                0.0,
            ))
            .child(tracked(
                edit_id.clone(),
                web_button(edit_id, label, ButtonLook::Ghost, Scale::Sm, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_edit(window, cx))),
            ));
        let save = tracked(
            save_id.clone(),
            web_button(save_id, "Save", ButtonLook::Primary, Scale::Sm, cx)
                .when(saving, |b| b.child(spinner(Size::Xs, t.accent_ink)))
                // `disabled:opacity-50` fades the button as one layer; gpui fades each paint, so the
                // label would sit on the faded fill. Opaque blends over the panel match it.
                .when(!dirty || saving, |b| {
                    let fade = |c: gpui::Hsla| t.panel.blend(c.opacity(0.5));
                    let fill = fade(t.accent);
                    b.bg(fill)
                        .border_color(fill)
                        .text_color(fade(t.accent_ink))
                        .cursor_default()
                })
                .when(dirty && !saving, |b| {
                    b.on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))
                }),
        );
        let status = status
            .map(|s| tracked(format!("{prefix}-status"), save_status(s, cx)).into_any_element());
        (status, edit.into_any_element(), save.into_any_element())
    }

    fn notes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editor = self.editor.read(cx);
        let error = editor.error().cloned();
        let conflict = editor.conflict();
        if error.is_none() && self.reveal_error.is_none() {
            return None;
        }
        let t = tokens(cx);
        let save = error.map(|e| {
            div()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .child(tracked("doc-error", error_note(e.message, e.remedy, cx)))
                .when(conflict, |el| {
                    el.child(
                        div().flex().child(tracked(
                            "doc-reload",
                            web_button(
                                "doc-reload",
                                "Reload from disk",
                                ButtonLook::Ghost,
                                Scale::Md,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                        )),
                    )
                })
        });
        let reveal = self.reveal_error.clone().map(|e| {
            dismissible(
                "doc-reveal-dismiss",
                e.message,
                e.remedy,
                cx.listener(|this, _, _, cx| {
                    this.reveal_error = None;
                    cx.notify();
                }),
                cx,
            )
        });
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(zpx(8.0))
                .p(zpx(16.0))
                .border_b_1()
                .border_color(t.edge)
                .children(save)
                .children(reveal)
                .into_any_element(),
        )
    }

    fn column(&self, memory: &Memory) -> gpui::Div {
        div()
            .mx_auto()
            .w_full()
            .px(zpx(32.0))
            .py(zpx(24.0))
            .when(memory.doc_narrow, |el| el.max_w(zpx(COLUMN_NARROW)))
    }

    fn read_body(
        &mut self,
        memory: &Memory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let min = window.viewport_size().height * 0.6;
        let body = if self.shown.trim().is_empty() {
            div()
                .typed(Type::BodyLg)
                .text_color(t.ink_4)
                .child("Empty document. Click to start writing.")
                .into_any_element()
        } else {
            hyprlayer_ui::markdown::view(&self.preview, cx)
                .mt(-hyprlayer_ui::markdown::lead(&self.shown))
                .on_reveal(self.reveal_handler())
                .into_any_element()
        };
        let preview = self.preview.clone();
        let content = div()
            .id("doc-scroll")
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            // No scrollspy: a manual scroll lets go of the jumped-to heading rather than misname it.
            .on_scroll(cx.listener(|this, _, _, cx| {
                if this.active.take().is_some() {
                    cx.notify();
                }
            }))
            .child(
                self.column(memory).child(tracked(
                    "doc-preview",
                    div()
                        .id("doc-preview")
                        .relative()
                        .flex()
                        .flex_col()
                        .min_h(min)
                        .cursor_text()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if preview.read(cx).selected_text().is_empty() {
                                this.enter_edit(window, cx);
                            }
                        }))
                        .child(body),
                )),
            );
        let weak = cx.weak_entity();
        scroll_area(
            content,
            &self.scroll,
            self.gutter,
            move |over, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.gutter = over;
                    cx.notify();
                });
            },
            t,
        )
        .into_any_element()
    }

    fn edit_body(&self, memory: &Memory, cx: &mut Context<Self>) -> AnyElement {
        let Some(state) = self.editor.read(cx).state().cloned() else {
            return div().flex_1().into_any_element();
        };
        let anchors = self.anchors.clone();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            // The doc scroller keeps its scrollbar's width in Tauri's edit mode too.
            .when(self.gutter, |el| el.mr(zpx(8.0)))
            .child(
                self.column(memory).flex_1().min_h_0().child(tracked(
                    "doc-editor",
                    div()
                        .id("doc-editor")
                        .relative()
                        .size_full()
                        // Capture: the editor's own Escape handler doesn't propagate.
                        .capture_action(
                            cx.listener(|this, _: &InputEscape, _, cx| this.exit_edit(cx)),
                        )
                        // A press elsewhere in the app ends editing, as the editor's blur does.
                        .on_mouse_down_out(cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            let on_toggle = TOGGLES.iter().any(|k| {
                                anchors
                                    .borrow()
                                    .get(k)
                                    .is_some_and(|b| b.contains(&e.position))
                            });
                            if !on_toggle {
                                this.exit_edit(cx);
                            }
                        }))
                        .child(
                            hyprlayer_ui::editor::editor(&state, false, Look::Prose, cx)
                                .h(relative(1.)),
                        ),
                )),
            )
            .into_any_element()
    }

    fn on_drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some((start, width)) = self.drag {
            let next = (width - f32::from(x - start)).clamp(RAIL_MIN, RAIL_MAX);
            self.change_memory(false, cx, |m| m.rail_width = Some(next));
            cx.notify();
        }
    }

    fn separator(&self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let edge = tokens(cx).edge;
        div()
            .id("doc-rail-separator")
            .relative()
            .flex_none()
            .w(zpx(8.0))
            .mx(zpx(-4.0))
            .h_full()
            .cursor_col_resize()
            .hover(move |s| s.bg(edge.opacity(0.6)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.drag = Some((e.position.x, width));
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    /// The preview's headings and code as the view rendered them; `null` until its parse lands.
    fn rendered(&self, cx: &App) -> Json {
        let text = self.preview.read(cx).rendered_text();
        if text.source() != self.shown || self.shown.is_empty() {
            return Json::Null;
        }
        let slice = |r: std::ops::Range<usize>| {
            text.range_for_source(r)
                .and_then(|r| text.as_str().get(r))
                .map(|s| s.trim().to_string())
        };
        let headings: Vec<Json> = self
            .outline
            .headings
            .iter()
            .filter_map(|h| slice(h.text.clone()).map(|s| json!({ "level": h.level, "text": s })))
            .collect();
        let code: Vec<Json> = self
            .outline
            .fences
            .iter()
            .filter_map(|f| slice(f.code.clone()).map(|s| json!({ "lang": f.lang, "text": s })))
            .collect();
        json!({ "headings": headings, "code": code })
    }

    /// A contents entry's text: as rendered when the view has it, else the source's.
    pub(super) fn heading_text(&self, range: std::ops::Range<usize>, cx: &App) -> String {
        let text = self.preview.read(cx).rendered_text();
        let rendered = (text.source() == self.shown)
            .then(|| text.range_for_source(range.clone()))
            .flatten()
            .and_then(|r| text.as_str().get(r).map(str::to_string));
        rendered
            .or_else(|| self.shown_or_buffer(cx).get(range).map(str::to_string))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    fn shown_or_buffer(&self, cx: &App) -> String {
        match self.mode {
            Mode::Read => self.shown.clone(),
            Mode::Edit => self.editor.read(cx).text(cx),
        }
    }

    pub fn dump(&self, cx: &App) -> Json {
        let editor = self.editor.read(cx);
        let memory = self.memory(cx);
        let head = self.head(cx);
        let fields: serde_json::Map<String, Json> = Field::ALL
            .iter()
            .map(|f| {
                let v = match self.field(*f, cx) {
                    Value::Str(s) => json!(s),
                    Value::List(l) => json!(l),
                };
                (f.key().to_string(), v)
            })
            .collect();
        let contents: Vec<Json> = self
            .outline
            .contents()
            .map(|h| json!({ "level": h.level, "text": self.heading_text(h.text.clone(), cx) }))
            .collect();
        json!({
            "id": self.id,
            "loaded": editor.base().is_some(),
            "relPath": head.as_ref().map(|h| &h.meta.rel_path),
            "title": self.title(cx),
            "mode": match self.mode { Mode::Read => "read", Mode::Edit => "edit" },
            "wide": !memory.doc_narrow,
            "rail": !memory.rail_hidden,
            "webUrl": self.web_url(cx),
            "dirty": editor.is_dirty(),
            "saving": editor.saving(),
            "stale": editor.base().and_then(|b| b.head.as_ref()).is_some_and(|h| h.stale),
            "status": editor.status(),
            "error": editor.error().map(|e| json!({ "code": e.code, "message": e.message, "remedy": e.remedy })),
            "conflict": editor.conflict(),
            "preview": self.rendered(cx),
            "contents": contents,
            "active": self.active,
            "fields": fields,
            "edited": self.fm.draft().map(|d| d.fields().map(Field::key).collect::<Vec<_>>()).unwrap_or_default(),
            "frontmatter": match self.fm { FmEdit::Fields(_) => "fields", FmEdit::Raw(_) => "raw" },
            "raw": match &self.fm { FmEdit::Raw(text) => Some(text.as_str()), FmEdit::Fields(_) => None },
            "related": self.related_dump(cx),
            "picker": self.picker_dump(cx),
            "text": editor.base().map(|_| editor.text(cx)),
            "webUrl": self.web_url(cx),
            "revealed": self.revealed,
        })
    }
}

impl Render for DocDetail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let memory = self.memory(cx);
        let loaded = self.loaded(cx);
        let unreadable = self.editor.read(cx).error().filter(|_| !loaded).cloned();
        let body = match (loaded, unreadable, self.mode) {
            (true, _, Mode::Read) => self.read_body(&memory, window, cx),
            (true, _, Mode::Edit) => self.edit_body(&memory, cx),
            (false, Some(e), _) => div()
                .p(zpx(24.0))
                .child(error_note(e.message, e.remedy, cx))
                .into_any_element(),
            (false, None, _) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(spinner(Size::Md, t.ink_dim))
                .into_any_element(),
        };
        if !loaded {
            return tracked("doc-detail", div().relative().size_full().child(body))
                .into_any_element();
        }
        let rail_width = memory.rail_width.unwrap_or(RAIL_W);
        let column = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.header(&memory, cx))
            .children(self.notes(cx))
            .child(body);
        let rail = (!memory.rail_hidden).then(|| {
            [
                self.separator(rail_width, cx),
                self.render_rail(rail_width, window, cx),
            ]
        });
        tracked(
            "doc-detail",
            div()
                .id("doc-detail")
                .relative()
                .size_full()
                .flex()
                .min_h_0()
                .key_context(editor::CONTEXT)
                .on_action(cx.listener(|this, _: &Save, window, cx| this.save(window, cx)))
                .when(self.drag.is_some(), |el| {
                    el.cursor_col_resize()
                        .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                            this.on_drag(e.position.x, cx)
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.end_drag(cx)),
                        )
                        // A release past the window's edge still ends the drag.
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.end_drag(cx)),
                        )
                })
                .child(column)
                .children(rail.into_iter().flatten())
                .children(self.render_picker(window, cx)),
        )
        .into_any_element()
    }
}
