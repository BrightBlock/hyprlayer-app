use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, FontWeight, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, relative,
};
use gpui_component::input::{EditorState, InputEvent};
use gpui_component::text::TextViewState;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::runtime::library::Document;
use hyprlayer_core::runtime::workstreams::ProjectMemory;
use hyprlayer_ui::button::{Look as ButtonLook, Scale, icon_button, web_button, web_button_state};
use hyprlayer_ui::editor::Look;
use hyprlayer_ui::icon::{Key, Size, icon, spinner};
use hyprlayer_ui::note::error_note;
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Tokens, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::card::{self, frontmatter_card};
use super::model::doc_title;
use super::{Doc, scroll_area};
use crate::connection::Notice;
use crate::error::UiError;
use crate::events::Topic;
use crate::features::files::Save;
use crate::features::files::editor::{self, Edited, TextEditor, save_status};
use crate::navigation::ShellServices;
use crate::query::{Query, fetch};
use crate::tabs::kinds::{self, TabKind, TabPlace, TabUpdate};

const CONFLICT: &str = "doc_conflict";

/// Which file the tab shows: a memory file is one `list_project_memory` lists by this path.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    Doc,
    Memory { name: String },
}

enum Mode {
    Preview,
    /// A thoughts doc in the shared editor.
    Editing(Entity<TextEditor>),
    MemoryEditing(Draft),
}

#[derive(Clone, Debug)]
enum Phase {
    Idle,
    Saving,
    Failed(UiError),
}

/// `DocPreviewTab`'s `Draft`: the file as read, the mtime the save sends, and the edit.
struct Draft {
    seed: String,
    base_mtime: f64,
    input: Entity<EditorState>,
    phase: Phase,
    _change: Subscription,
}

impl Draft {
    fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    /// `draft.content === draft.seed`, over the LF the editor hands back.
    fn changed(&self, cx: &App) -> bool {
        self.text(cx).replace("\r\n", "\n") != self.seed.replace("\r\n", "\n")
    }

    fn error(&self) -> Option<&UiError> {
        match &self.phase {
            Phase::Failed(e) => Some(e),
            _ => None,
        }
    }
}

/// Memory drafts of closed tabs, by workstream and path: `DocPreviewTab`'s module-level `drafts`.
#[derive(Default)]
struct Drafts(HashMap<(String, String), (String, String, f64)>);

impl Global for Drafts {}

pub struct DocPreviewTab {
    place: TabPlace,
    id: String,
    loaded_id: Option<String>,
    services: ShellServices,
    doc: Entity<Query<String, Document>>,
    memory: Entity<Query<String, ProjectMemory>>,
    mode: Mode,
    preview: Entity<TextViewState>,
    shown: String,
    /// The first read has decided whether a stashed buffer reopens in edit.
    settled: bool,
    scroll: ScrollHandle,
    gutter: bool,
    /// A dirty editor Done left: the next Edit resumes it, as the Library detail's Done does.
    held: Option<Entity<TextEditor>>,
    _doc_sub: Subscription,
    _editing: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl DocPreviewTab {
    fn open_doc_query(
        services: &ShellServices,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Entity<Query<String, Document>> {
        let (connection, io) = (services.connection.clone(), services.io.clone());
        let id = id.to_string();
        cx.new(|cx| {
            let read = fetch(|c: Arc<RpcClient>, id: String| async move { c.get_doc(id).await });
            Query::new(id.clone(), &[Topic::Docs], read, connection, io, cx)
                .with_scope(crate::events::for_doc(id))
        })
    }

    fn new(place: TabPlace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let services = cx.global::<ShellServices>().clone();
        let id = place.spec.key.clone().unwrap_or_default();
        let doc = Self::open_doc_query(&services, &id, cx);
        let (connection, io) = (services.connection.clone(), services.io.clone());
        let memory = cx.new(|cx| {
            let read =
                fetch(
                    |c: Arc<RpcClient>, ws: String| async move { c.list_project_memory(ws).await },
                );
            Query::new(place.workstream.clone(), &[], read, connection, io, cx)
        });
        let doc_sub = cx.observe_in(&doc, window, |this, _, window, cx| this.landed(window, cx));
        let subscriptions = vec![
            cx.observe_in(&memory, window, |this, _, window, cx| {
                this.landed(window, cx)
            }),
            cx.subscribe(&services.connection, |this, _, notice: &Notice, cx| {
                if let Notice::Runtime(event) = notice
                    && matches!(event.as_ref(), RuntimeEvent::ThoughtsIndexUpdated { .. })
                    && this.doc.read(cx).error().is_some()
                {
                    this.doc.update(cx, |q, cx| q.invalidate(cx));
                }
            }),
        ];
        let kept = cx
            .default_global::<Drafts>()
            .0
            .remove(&(place.workstream.clone(), id.clone()));
        let mut this = Self {
            place,
            id,
            loaded_id: None,
            services,
            doc,
            memory,
            mode: Mode::Preview,
            preview: cx.new(|cx| TextViewState::markdown("", cx)),
            shown: String::new(),
            settled: false,
            scroll: ScrollHandle::new(),
            gutter: false,
            held: None,
            _doc_sub: doc_sub,
            _editing: Vec::new(),
            _subscriptions: subscriptions,
        };
        if let Some((seed, text, base_mtime)) = kept {
            this.mode = Mode::MemoryEditing(this.draft(seed, &text, base_mtime, window, cx));
        }
        this
    }

    /// `None` until `list_project_memory` answers; a failed listing leaves a thoughts doc.
    fn source(&self, cx: &App) -> Option<Source> {
        let memory = self.memory.read(cx);
        match memory.last() {
            Some(m) => Some(
                m.files
                    .iter()
                    .find(|f| f.path == self.id)
                    .map_or(Source::Doc, |f| Source::Memory {
                        name: f.name.clone(),
                    }),
            ),
            None => memory.error().map(|_| Source::Doc),
        }
    }

    fn read(&self, cx: &App) -> Option<Document> {
        self.doc.read(cx).last().cloned()
    }

    /// The preview follows each read, and on the first settled one a buffer stashed when its tab
    /// closed reopens in the editor. The tab keeps the title its opener gave it.
    fn landed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.read(cx) else {
            return cx.notify();
        };
        let renamed = self
            .loaded_id
            .as_deref()
            .is_some_and(|prev| prev != doc.meta.id);
        self.loaded_id = Some(doc.meta.id.clone());
        if doc.meta.id != self.id {
            self.id = doc.meta.id.clone();
            if renamed {
                self.place.spec.key = Some(self.id.clone());
                kinds::update(
                    &self.place,
                    TabUpdate {
                        key: Some(self.id.clone()),
                        title: Some(doc_title(&doc.meta)),
                        ..Default::default()
                    },
                    cx,
                );
            }
            let next = Self::open_doc_query(&self.services, &self.id, cx);
            self._doc_sub =
                cx.observe_in(&next, window, |this, _, window, cx| this.landed(window, cx));
            self.doc = next;
        }
        if doc.body != self.shown {
            self.preview.update(cx, |p, cx| p.set_text(&doc.body, cx));
            self.shown = doc.body.clone();
        }
        if let Some(Source::Doc) = self.source(cx).filter(|_| !self.settled) {
            self.settled = true;
            if matches!(self.mode, Mode::Preview) && editor::stashed(&doc.meta.id, cx) {
                self.edit(window, cx);
            }
        }
        cx.notify();
    }

    fn draft(
        &self,
        seed: String,
        text: &str,
        base_mtime: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Draft {
        let input = hyprlayer_ui::editor::code_editor(Some(&self.id), text, Look::Code, window, cx);
        let change = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Draft {
            seed,
            base_mtime,
            input,
            phase: Phase::Idle,
            _change: change,
        }
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.source(cx) {
            Some(Source::Doc) => {
                let source = Rc::new(Doc::new(self.id.clone()));
                let services = self.services.clone();
                let held = self.held.take();
                // A resumed editor has opened already, so it never sends `Opened` again.
                if let Some(state) = held.as_ref().and_then(|e| e.read(cx).state().cloned()) {
                    state.update(cx, |s, cx| s.focus(window, cx));
                }
                let editor = held.unwrap_or_else(|| {
                    cx.new(|cx| TextEditor::new(source, services, None, window, cx))
                });
                self._editing = vec![
                    cx.observe(&editor, |_, _, cx| cx.notify()),
                    cx.subscribe_in(&editor, window, |_, editor, event, window, cx| {
                        if matches!(event, Edited::Opened)
                            && let Some(state) = editor.read(cx).state().cloned()
                        {
                            state.update(cx, |s, cx| s.focus(window, cx));
                        }
                    }),
                ];
                self.mode = Mode::Editing(editor);
            }
            Some(Source::Memory { .. }) => {
                if let Some(doc) = self.read(cx) {
                    let draft =
                        self.draft(doc.content.clone(), &doc.content, doc.mtime_ms, window, cx);
                    draft.input.update(cx, |s, cx| s.focus(window, cx));
                    self.mode = Mode::MemoryEditing(draft);
                }
            }
            None => {}
        }
        cx.notify();
    }

    /// Done, or a memory draft's Cancel.
    fn leave(&mut self, cx: &mut Context<Self>) {
        if let Mode::Editing(editor) = std::mem::replace(&mut self.mode, Mode::Preview) {
            self.held = editor.read(cx).is_dirty().then_some(editor);
        }
        self._editing.clear();
        cx.notify();
    }

    fn is_dirty(&self, cx: &App) -> bool {
        match &self.mode {
            Mode::Editing(editor) => editor.read(cx).is_dirty(),
            Mode::MemoryEditing(draft) => draft.changed(cx),
            Mode::Preview => self.held.is_some(),
        }
    }

    /// What a closing tab keeps: a dirty buffer, or the memory draft whatever its state.
    fn keep(&mut self, cx: &mut Context<Self>) {
        match &self.mode {
            Mode::Editing(editor) => editor::stash(&editor.clone().into(), cx),
            Mode::MemoryEditing(draft) => {
                let kept = (draft.seed.clone(), draft.text(cx), draft.base_mtime);
                cx.default_global::<Drafts>()
                    .0
                    .insert((self.place.workstream.clone(), self.id.clone()), kept);
            }
            Mode::Preview => {
                if let Some(editor) = &self.held {
                    editor::stash(&editor.clone().into(), cx);
                }
            }
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.mode {
            Mode::Editing(editor) => editor.clone().update(cx, |e, cx| e.save(window, cx)),
            Mode::MemoryEditing(_) => self.save_memory(window, cx),
            Mode::Preview => {}
        }
    }

    fn can_save_memory(&self, cx: &App) -> bool {
        let file = matches!(self.source(cx), Some(Source::Memory { .. }));
        match &self.mode {
            Mode::MemoryEditing(d) => file && d.changed(cx) && !matches!(d.phase, Phase::Saving),
            _ => false,
        }
    }

    fn save_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Source::Memory { name }), true) = (self.source(cx), self.can_save_memory(cx))
        else {
            return;
        };
        let Mode::MemoryEditing(draft) = &mut self.mode else {
            return;
        };
        draft.phase = Phase::Saving;
        let (ws, content, base) = (
            self.place.workstream.clone(),
            draft.text(cx),
            draft.base_mtime,
        );
        cx.notify();
        self.services.call_in(
            move |c| async move { c.save_project_memory_file(ws, name, content, base).await },
            |this, result, _, cx| {
                match result {
                    Ok(()) => {
                        this.mode = Mode::Preview;
                        // No runtime event names a memory file, so both reads go again by hand.
                        this.doc.update(cx, |q, cx| q.invalidate(cx));
                        this.memory.update(cx, |q, cx| q.invalidate(cx));
                    }
                    Err(e) => {
                        if let Mode::MemoryEditing(draft) = &mut this.mode {
                            draft.phase = Phase::Failed(e);
                        }
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// `reload`: re-read the file and seed a new draft from it, still editing.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Mode::Editing(editor) = &self.mode {
            return editor.clone().update(cx, |e, cx| e.reload(window, cx));
        }
        let id = self.id.clone();
        self.services.call_in(
            move |c| async move { c.get_doc(id).await },
            |this, result, window, cx| {
                match result {
                    Ok(doc) => {
                        let draft =
                            this.draft(doc.content.clone(), &doc.content, doc.mtime_ms, window, cx);
                        this.doc.update(cx, |q, cx| q.set(doc, cx));
                        this.mode = Mode::MemoryEditing(draft);
                    }
                    Err(e) => {
                        if let Mode::MemoryEditing(draft) = &mut this.mode {
                            draft.phase = Phase::Failed(e);
                        }
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// The editor inside, for the drive bridge's typing.
    pub fn text_editor(&self) -> Option<&Entity<TextEditor>> {
        match &self.mode {
            Mode::Editing(editor) => Some(editor),
            _ => None,
        }
    }

    fn error(&self, cx: &App) -> Option<UiError> {
        match &self.mode {
            Mode::Editing(editor) => editor.read(cx).error().cloned(),
            Mode::MemoryEditing(draft) => draft.error().cloned(),
            Mode::Preview => self
                .doc
                .read(cx)
                .error()
                .filter(|_| self.read(cx).is_none())
                .cloned(),
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        let doc = self.doc.read(cx).last();
        let (mode, loaded, text, dirty, saving, status) = match &self.mode {
            Mode::Preview => (
                "preview",
                doc.is_some() && self.source(cx).is_some(),
                doc.map(|_| self.shown.clone()),
                false,
                false,
                None,
            ),
            Mode::Editing(editor) => {
                let e = editor.read(cx);
                (
                    "edit",
                    e.base().is_some(),
                    e.base().map(|_| e.text(cx)),
                    e.is_dirty(),
                    e.saving(),
                    e.status(),
                )
            }
            Mode::MemoryEditing(d) => (
                "memoryEdit",
                true,
                Some(d.text(cx)),
                d.changed(cx),
                matches!(d.phase, Phase::Saving),
                None,
            ),
        };
        let error = self.error(cx);
        json!({
            "source": self.source(cx).map(|s| match s { Source::Doc => "doc", Source::Memory { .. } => "memory" }),
            "mode": mode,
            "loaded": loaded,
            "relPath": doc.map(|d| &d.meta.rel_path),
            "title": doc.map(|d| doc_title(&d.meta)),
            "card": doc.map(|d| card::dump(&d.meta)),
            "text": text,
            "dirty": dirty,
            "saving": saving,
            "status": status,
            "canSave": match &self.mode {
                Mode::Editing(_) => dirty && !saving,
                _ => self.can_save_memory(cx),
            },
            "error": error.as_ref().map(|e| json!({ "code": e.code, "message": e.message, "remedy": e.remedy })),
            "conflict": error.is_some_and(|e| e.code == CONFLICT),
        })
    }

    fn controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let ghost = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            tracked(
                id,
                web_button(id, label, ButtonLook::Ghost, Scale::Md, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.leave(cx))),
            )
            .into_any_element()
        };
        match &self.mode {
            Mode::Preview => {
                let ready = self.read(cx).is_some();
                let (label, doc) = match self.source(cx) {
                    Some(Source::Memory { .. }) if ready => ("Edit memory file", false),
                    Some(Source::Doc) if ready => ("Edit document", true),
                    _ => return Vec::new(),
                };
                let button = tracked(
                    "doc-tab-edit",
                    icon_button("doc-tab-edit", false, false, cx)
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(label).build(window, cx)
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.edit(window, cx)))
                        .child(icon(Key::Edit, Size::Sm)),
                );
                vec![match doc {
                    true => div()
                        .h_0()
                        .flex()
                        .items_center()
                        .child(button)
                        .into_any_element(),
                    false => button.into_any_element(),
                }]
            }
            Mode::Editing(editor) => {
                let e = editor.read(cx);
                let (dirty, saving, status) = (e.is_dirty(), e.saving(), e.status());
                let status = status
                    .map(|s| tracked("doc-tab-status", save_status(s, cx)).into_any_element());
                status
                    .into_iter()
                    .chain([
                        ghost("doc-tab-done", "Done", cx),
                        save_button(dirty && !saving, saving, cx),
                    ])
                    .collect()
            }
            Mode::MemoryEditing(d) => {
                let saving = matches!(d.phase, Phase::Saving);
                let can = self.can_save_memory(cx);
                vec![
                    ghost("doc-tab-cancel", "Cancel", cx),
                    save_button(can, saving, cx),
                ]
            }
        }
    }

    fn notes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let error = self
            .error(cx)
            .filter(|_| !matches!(self.mode, Mode::Preview))?;
        let conflict = error.code == CONFLICT;
        Some(
            div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .child(tracked(
                    "doc-tab-error",
                    error_note(error.message, error.remedy, cx).relative(),
                ))
                .when(conflict, |el| {
                    el.child(
                        div().flex().child(tracked(
                            "doc-tab-reload",
                            web_button(
                                "doc-tab-reload",
                                "Reload from disk",
                                ButtonLook::Ghost,
                                Scale::Md,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                        )),
                    )
                })
                .into_any_element(),
        )
    }

    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        // CodeMirror's `minHeight="60vh"`.
        let tall = window.viewport_size().height * 0.6;
        let editor =
            |state: &Entity<EditorState>, look: Look, cx: &App| {
                tracked(
                    "doc-tab-editor",
                    div().id("doc-tab-editor").relative().h(tall).child(
                        hyprlayer_ui::editor::editor(state, false, look, cx).h(relative(1.)),
                    ),
                )
                .into_any_element()
            };
        let editing = match &self.mode {
            Mode::Editing(e) => Some(
                e.read(cx)
                    .state()
                    .map_or_else(|| loading(t), |s| editor(s, Look::Prose, cx)),
            ),
            Mode::MemoryEditing(d) => Some(editor(&d.input, Look::Code, cx)),
            Mode::Preview => None,
        };
        if let Some(editing) = editing {
            return div()
                .flex()
                .flex_col()
                .gap(zpx(12.0))
                .children(self.notes(cx))
                .child(editing)
                .into_any_element();
        }
        match (self.read(cx), self.error(cx)) {
            (Some(doc), _) => div()
                .flex()
                .flex_col()
                .gap(zpx(16.0))
                .child(frontmatter_card(&doc.meta, cx))
                .child(tracked(
                    "doc-tab-body",
                    div().relative().flex().flex_col().child(
                        hyprlayer_ui::markdown::view(&self.preview, cx)
                            .mt(-hyprlayer_ui::markdown::lead(&doc.body)),
                    ),
                ))
                .into_any_element(),
            (None, Some(e)) => error_note(e.message, e.remedy, cx).into_any_element(),
            (None, None) => loading(t),
        }
    }
}

/// `<Button variant="primary" busy disabled>Save</Button>`.
fn save_button(enabled: bool, saving: bool, cx: &mut Context<DocPreviewTab>) -> AnyElement {
    tracked(
        "doc-tab-save",
        web_button_state(
            "doc-tab-save",
            "Save",
            ButtonLook::Primary,
            Scale::Md,
            saving,
            !enabled,
            cx,
        )
        .when(enabled, |b| {
            b.on_click(cx.listener(|this, _, window, cx| this.save(window, cx)))
        }),
    )
    .into_any_element()
}

fn loading(t: Tokens) -> AnyElement {
    tracked(
        "doc-tab-loading",
        div()
            .relative()
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .typed(Type::Body)
            .text_color(t.ink_dim)
            .child(spinner(Size::Sm, t.ink_dim))
            .child("Loading document…"),
    )
    .into_any_element()
}

impl Render for DocPreviewTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let label: SharedString = self
            .read(cx)
            .map_or_else(|| self.place.spec.title.clone(), |d| d.meta.rel_path)
            .into();
        let header = div()
            .mb(zpx(16.0))
            .pb(zpx(12.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(
                div()
                    .flex_none()
                    .text_color(t.ink)
                    .child(icon(Key::Doc, Size::Md)),
            )
            .child(
                tracked("doc-tab-path", div().relative().min_w_0().truncate())
                    .typed(Type::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.ink)
                    .child(label),
            )
            .child(
                div()
                    .ml_auto()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .children(self.controls(cx)),
            );
        let body = self.body(window, cx);
        let content = div()
            .id("doc-tab-scroll")
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(zpx(20.0))
            .child(div().mx_auto().w(relative(0.9)).child(header).child(body));
        let weak = cx.weak_entity();
        tracked(
            "doc-tab",
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .key_context(editor::CONTEXT)
                .on_action(cx.listener(|this, _: &Save, window, cx| {
                    if matches!(this.mode, Mode::Editing(_)) {
                        this.save(window, cx);
                    }
                }))
                .child(scroll_area(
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
                )),
        )
    }
}

pub(super) struct Kind;

impl TabKind for Kind {
    fn open(&self, place: &TabPlace, window: &mut Window, cx: &mut App) -> AnyView {
        let place = place.clone();
        cx.new(|cx| DocPreviewTab::new(place, window, cx)).into()
    }

    fn close(&self, _: &TabPlace, view: Option<&AnyView>, _: bool, cx: &mut App) {
        if let Some(tab) = view.and_then(|v| v.clone().downcast::<DocPreviewTab>().ok()) {
            tab.update(cx, |t, cx| t.keep(cx));
        }
    }

    fn dirty(&self, view: &AnyView, cx: &App) -> bool {
        view.clone()
            .downcast::<DocPreviewTab>()
            .is_ok_and(|t| t.read(cx).is_dirty(cx))
    }

    fn dump(&self, view: &AnyView, cx: &App) -> Value {
        view.clone()
            .downcast::<DocPreviewTab>()
            .map(|t| t.read(cx).dump(cx))
            .unwrap_or(Value::Null)
    }
}
