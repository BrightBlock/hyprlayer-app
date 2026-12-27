//! One text buffer over a server file, for the doc editor and the file viewer (`useDocSave`,
//! `FileViewerTab`). A save sends the mtime it read; a conflict keeps the buffer and offers
//! "Reload from disk"; an outside edit is adopted only while clean; a dirty buffer outlives its tab.
//! A doc's frontmatter edit rides beside the buffer and saves with it.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyView, App, AppContext as _, Context, Div, Entity, EventEmitter, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, relative,
};
use gpui_component::input::{EditorState, InputEvent};
use gpui_component::text::TextViewState;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::index::DocMeta;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::runtime::library::FrontmatterEdit;
use hyprlayer_ui::button::{Variant, button};
use hyprlayer_ui::editor::Look;
use hyprlayer_ui::icon::{Key, Size, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::{Ground, tokens};
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};

use super::Save;
use crate::connection::Notice;
use crate::error::UiError;
use crate::navigation::ShellServices;
use crate::query::Fetched;
use crate::tabs::kinds::{self, TabPlace, TabUpdate};

pub const CONTEXT: &str = "TextEditor";
const SAVED_FLASH: Duration = Duration::from_millis(1800);

/// A read or a save: what the buffer is dirty against, and the mtime the next save sends.
#[derive(Clone, Debug)]
pub struct Base {
    pub text: String,
    pub mtime: f64,
    /// The name events use for the file (a doc's indexed id), and its stash key.
    pub id: String,
    /// The header's path.
    pub label: String,
    /// The tab's title, when the file names its own.
    pub title: Option<String>,
    /// A doc's frontmatter as read, beside its body in `text`.
    pub head: Option<Arc<Head>>,
}

#[derive(Clone, Debug)]
pub struct Head {
    pub meta: DocMeta,
    /// The block between the fences, as written.
    pub raw: Option<String>,
    pub error: Option<String>,
    /// The keys the file itself holds, so an indexer-derived value never reads as written.
    pub keys: Vec<String>,
    /// Kept from before a save whose read-back failed, so it may not be what the file holds.
    pub stale: bool,
}

pub trait Source: 'static {
    /// For the grammar and the markdown check.
    fn path(&self) -> &str;
    fn read(&self, client: Arc<RpcClient>) -> Fetched<Base>;
    /// Writes `text`, and a doc's `frontmatter` edit, over `base` with the mtime it was read at.
    fn write(
        &self,
        client: Arc<RpcClient>,
        text: String,
        frontmatter: Option<FrontmatterEdit>,
        base: Base,
    ) -> Fetched<Base>;
    fn conflict(&self) -> &'static str;
    fn changed_by(&self, event: &RuntimeEvent, base: &Base) -> bool;
    /// The part the preview renders; `None` for a file that isn't markdown.
    fn preview<'a>(&self, text: &'a str) -> Option<&'a str>;
    fn look(&self) -> Look;
    fn follow(&self, _id: &str) {}
}

/// Dirty buffers of closed tabs by `Base::id`, with the base each was edited from.
#[derive(Default)]
struct Stash(HashMap<String, (String, String)>);

impl Global for Stash {}

/// What a closing tab keeps: its buffer, if dirty.
pub fn stash(view: &AnyView, cx: &mut App) {
    let Ok(editor) = view.clone().downcast::<TextEditor>() else {
        return;
    };
    let kept = {
        let e = editor.read(cx);
        e.base.clone().map(|base| (base, e.dirty, e.text(cx)))
    };
    if let Some((base, dirty, text)) = kept {
        let stash = &mut cx.default_global::<Stash>().0;
        if dirty {
            stash.insert(base.id, (base.text, text));
        } else {
            stash.remove(&base.id);
        }
    }
}

/// A closed tab left a dirty buffer for the file `id` names.
pub fn stashed(id: &str, cx: &App) -> bool {
    cx.try_global::<Stash>()
        .is_some_and(|s| s.0.contains_key(id))
}

pub fn dump(view: &AnyView, cx: &App) -> Value {
    view.clone()
        .downcast::<TextEditor>()
        .map(|e| e.read(cx).dump(cx))
        .unwrap_or(Value::Null)
}

/// CodeMirror hands back LF, so the buffer compares against that.
fn lf(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains("\r\n") {
        text.replace("\r\n", "\n").into()
    } else {
        text.into()
    }
}

/// The save's lifecycle; dirtiness is the buffer against its base, so it lives apart.
#[derive(Clone, Debug)]
enum Phase {
    Idle,
    Saving,
    /// The flash after a save, until `SAVED_FLASH` passes or the next save.
    Saved,
    /// The last save or reload failed; a conflict offers "Reload from disk".
    Failed(UiError),
}

pub enum Edited {
    Opened,
    Saved,
    SaveFailed,
    /// Reload or an adopted outside edit took the file, edits gone.
    Replaced,
}

impl EventEmitter<Edited> for TextEditor {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    Open,
    Reload,
    /// An outside edit, taken only while the buffer is clean.
    Adopt,
}

pub struct TextEditor {
    source: Rc<dyn Source>,
    services: ShellServices,
    /// `None` when embedded rather than a tab.
    place: Option<TabPlace>,
    base: Option<Base>,
    editor: Option<Entity<EditorState>>,
    dirty: bool,
    phase: Phase,
    /// The frontmatter edit the next save sends; pending makes the buffer dirty.
    beside: Option<FrontmatterEdit>,
    reading: bool,
    orphaned: bool,
    /// A change landed while a read was in flight, so it reads once more.
    again: bool,
    flashes: u64,
    /// The read that should have opened the buffer failed.
    unreadable: Option<UiError>,
    preview: Option<Entity<TextViewState>>,
    _preview_debounce: Option<gpui::Task<()>>,
    /// A tab's editor; the Library's leaves closed tabs' buffers alone, as `useDocSave` has none.
    stashes: bool,
    _notices: Subscription,
    _edits: Option<Subscription>,
}

impl TextEditor {
    pub fn new(
        source: Rc<dyn Source>,
        services: ShellServices,
        place: Option<TabPlace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let notices = cx.subscribe_in(&services.connection, window, Self::on_notice);
        let mut this = Self {
            source,
            services,
            place,
            base: None,
            editor: None,
            dirty: false,
            phase: Phase::Idle,
            beside: None,
            reading: false,
            orphaned: false,
            again: false,
            flashes: 0,
            unreadable: None,
            preview: None,
            _preview_debounce: None,
            stashes: true,
            _notices: notices,
            _edits: None,
        };
        this.read(Then::Open, window, cx);
        this
    }

    pub fn without_stash(mut self) -> Self {
        self.stashes = false;
        self
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor
            .as_ref()
            .map(|e| e.read(cx).value().to_string())
            .unwrap_or_default()
    }

    pub fn base(&self) -> Option<&Base> {
        self.base.as_ref()
    }

    pub fn state(&self) -> Option<&Entity<EditorState>> {
        self.editor.as_ref()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn saving(&self) -> bool {
        matches!(self.phase, Phase::Saving)
    }

    pub fn beside(&self) -> Option<&FrontmatterEdit> {
        self.beside.as_ref()
    }

    /// The last failure: a save's or reload's, else the open's.
    pub fn error(&self) -> Option<&UiError> {
        match &self.phase {
            Phase::Failed(e) => Some(e),
            _ => self.unreadable.as_ref(),
        }
    }

    pub fn conflict(&self) -> bool {
        self.error()
            .is_some_and(|e| e.code == self.source.conflict())
    }

    pub fn set_beside(&mut self, edit: Option<FrontmatterEdit>, cx: &mut Context<Self>) {
        if self.beside != edit {
            self.beside = edit;
            self.edited(cx);
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read(Then::Reload, window, cx);
    }

    fn read_only(&self) -> bool {
        self.base.as_ref().is_some_and(|b| b.text.contains('\0'))
    }

    fn markdown(&self) -> bool {
        self.source.preview("").is_some()
    }

    fn on_notice(
        &mut self,
        _: &Entity<crate::connection::Connection>,
        notice: &Notice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wanted = match notice {
            Notice::Connected | Notice::EventsMissed => true,
            Notice::Runtime(event) => {
                (self.orphaned
                    && matches!(event.as_ref(), RuntimeEvent::ThoughtsIndexUpdated { .. }))
                    || self
                        .base
                        .as_ref()
                        .is_some_and(|base| self.source.changed_by(event, base))
            }
            Notice::Lost => false,
        };
        if !wanted {
            return;
        }
        if self.base.is_none() {
            self.read(Then::Open, window, cx);
        } else if !self.dirty && !self.saving() {
            self.read(Then::Adopt, window, cx);
        }
    }

    fn read(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading && then != Then::Reload {
            self.again = true;
            return;
        }
        self.reading = true;
        let source = self.source.clone();
        self.services.call_in(
            move |client| source.read(client),
            move |this, result, window, cx| {
                this.reading = false;
                match (result, then) {
                    (Ok(base), Then::Open) => {
                        this.orphaned = false;
                        this.open(base, window, cx);
                    }
                    (Ok(base), Then::Reload) => {
                        this.orphaned = false;
                        this.replace(base, window, cx);
                    }
                    (Ok(base), Then::Adopt) => {
                        this.orphaned = false;
                        let moved = this.base.as_ref().is_some_and(|b| {
                            b.mtime != base.mtime
                                || b.id != base.id
                                || b.label != base.label
                                || b.head.as_ref().is_some_and(|h| h.stale)
                        });
                        if moved && !this.dirty && !this.saving() {
                            this.replace(base, window, cx);
                        }
                    }
                    (Err(e), Then::Open) => this.unreadable = Some(e),
                    (Err(e), Then::Reload) => this.phase = Phase::Failed(e),
                    (Err(_), Then::Adopt) => this.orphaned = true,
                }
                if std::mem::take(&mut this.again) && this.base.is_some() {
                    this.read(Then::Adopt, window, cx);
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn open(&mut self, base: Base, window: &mut Window, cx: &mut Context<Self>) {
        let restored = self
            .stashes
            .then(|| cx.default_global::<Stash>().0.remove(&base.id))
            .flatten()
            .filter(|(edited_from, _)| *edited_from == base.text)
            .map(|(_, text)| text);
        let text = restored.as_deref().unwrap_or(&base.text);
        let editor = hyprlayer_ui::editor::code_editor(
            Some(self.source.path()),
            text,
            self.source.look(),
            window,
            cx,
        );
        self._edits = Some(cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(cx);
            }
        }));
        if let Some((place, title)) = self.place.as_ref().zip(base.title.clone()) {
            kinds::update(
                place,
                TabUpdate {
                    title: Some(title),
                    ..Default::default()
                },
                cx,
            );
        }
        self.source.follow(&base.id);
        self.unreadable = None;
        self.editor = Some(editor);
        self.base = Some(base);
        self.edited_now(cx);
        cx.emit(Edited::Opened);
    }

    /// Reload and adopt: the buffer becomes the file, edits and undo history gone.
    fn replace(&mut self, base: Base, window: &mut Window, cx: &mut Context<Self>) {
        self.source.follow(&base.id);
        if let Some(place) = &mut self.place {
            let renamed = place.spec.key.as_deref() != Some(base.id.as_str());
            if renamed {
                place.spec.key = Some(base.id.clone());
            }
            if renamed || base.title.is_some() {
                kinds::update(
                    place,
                    TabUpdate {
                        key: renamed.then(|| base.id.clone()),
                        title: base.title.clone(),
                        ..Default::default()
                    },
                    cx,
                );
            }
        }
        if let Some(editor) = &self.editor {
            let text = base.text.clone();
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        self.base = Some(base);
        self.phase = Phase::Idle;
        self.beside = None;
        self.edited_now(cx);
        cx.emit(Edited::Replaced);
    }

    fn text_dirty(&self, text: &str) -> bool {
        self.base.as_ref().is_some_and(|b| lf(text) != lf(&b.text))
    }

    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        if let Some((preview, shown)) = self.preview.clone().zip(self.source.preview(&text)) {
            let shown = shown.to_string();
            preview.update(cx, |p, cx| p.set_text(&shown, cx));
        }
    }

    fn edited_now(&mut self, cx: &mut Context<Self>) {
        self._preview_debounce = None;
        let text = self.text(cx);
        self.dirty = self.base.is_some() && (self.text_dirty(&text) || self.beside.is_some());
        self.sync_preview(cx);
        cx.notify();
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        const PREVIEW_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);
        let text = self.text(cx);
        self.dirty = self.base.is_some() && (self.text_dirty(&text) || self.beside.is_some());
        if self.preview.is_some() {
            self._preview_debounce = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
                let _ = this.update(cx, |this, cx| {
                    this._preview_debounce = None;
                    this.sync_preview(cx);
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// The drive bridge's typing, at the cursor.
    pub fn type_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone().filter(|_| !self.read_only()) else {
            return;
        };
        editor.update(cx, |s, cx| {
            s.focus(window, cx);
            s.insert(text.to_string(), window, cx);
        });
        self.edited(cx);
    }

    pub fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        if !self.markdown() {
            return;
        }
        self._preview_debounce = None;
        self.preview = match self.preview.take() {
            Some(_) => None,
            None => {
                let text = self.text(cx);
                let shown = self.source.preview(&text).unwrap_or_default().to_string();
                Some(cx.new(|cx| TextViewState::markdown(&shown, cx)))
            }
        };
        cx.notify();
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(base) = self.base.clone() else {
            return;
        };
        if !self.dirty || self.saving() || self.read_only() {
            return;
        }
        // `worktree_write_file` skips its conflict check for a zero mtime.
        if base.mtime <= 0.0 {
            self.phase = Phase::Failed(UiError {
                code: "unknown_mtime".into(),
                message: "This file's modification time is unknown, so saving could overwrite \
                          an edit made elsewhere."
                    .into(),
                remedy: Some("Reload it from disk, then save again.".into()),
            });
            cx.emit(Edited::SaveFailed);
            cx.notify();
            return;
        }
        self.phase = Phase::Saving;
        cx.notify();
        let edited = self.text(cx);
        // An untouched body goes back byte for byte, CRLFs and all.
        let text = if self.text_dirty(&edited) {
            edited
        } else {
            base.text.clone()
        };
        let (source, sent) = (self.source.clone(), self.beside.clone());
        let frontmatter = sent.clone();
        self.services.call_in(
            move |client| source.write(client, text, frontmatter, base),
            move |this, result, window, cx| {
                match result {
                    Ok(base) => {
                        let stale = base.head.as_ref().is_some_and(|h| h.stale);
                        this.base = Some(base);
                        if this.beside == sent {
                            this.beside = None;
                        }
                        this.flash(cx);
                        this.edited(cx);
                        cx.emit(Edited::Saved);
                        if stale {
                            this.read(Then::Adopt, window, cx);
                        }
                    }
                    Err(e) => {
                        this.phase = Phase::Failed(e);
                        cx.emit(Edited::SaveFailed);
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn flash(&mut self, cx: &mut Context<Self>) {
        self.flashes += 1;
        self.phase = Phase::Saved;
        let flash = self.flashes;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVED_FLASH).await;
            let _ = this.update(cx, |this, cx| {
                if this.flashes == flash && matches!(this.phase, Phase::Saved) {
                    this.phase = Phase::Idle;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `SaveStatus`.
    pub fn status(&self) -> Option<&'static str> {
        match self.phase {
            _ if self.read_only() => Some("Read-only"),
            Phase::Saving => Some("Saving…"),
            _ if self.dirty => Some("Unsaved"),
            Phase::Saved => Some("Saved"),
            _ => None,
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "label": self.base.as_ref().map(|b| &b.label),
            "loaded": self.base.is_some(),
            "text": self.editor.as_ref().map(|_| self.text(cx)),
            "dirty": self.dirty,
            "saving": self.saving(),
            "status": self.status(),
            "readOnly": self.read_only(),
            "error": self.error().map(|e| json!({
                "code": e.code,
                "message": e.message,
                "remedy": e.remedy,
            })),
            "preview": self.preview.is_some(),
        })
    }
}

impl Render for TextEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let clean = !self.dirty || self.saving() || self.read_only();
        let label = self
            .base
            .as_ref()
            .map_or(self.source.path(), |b| b.label.as_str())
            .to_string();
        let header = div()
            .h(zpx(36.0))
            .flex_none()
            .px(zpx(16.0))
            .flex()
            .items_center()
            .gap(zpx(8.0))
            .border_b_1()
            .border_color(t.edge)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .typed(Type::Meta)
                    .text_color(t.ink_dim)
                    .child(label),
            )
            .children(
                self.status()
                    .map(|s| tracked("editor-status", save_status(s, cx))),
            )
            .when(self.markdown(), |el| {
                let label = if self.preview.is_some() {
                    "Edit raw"
                } else {
                    "Preview"
                };
                el.child(tracked(
                    "editor-preview-toggle",
                    button(
                        "editor-preview-toggle",
                        label,
                        Variant::Subtle,
                        Ground::Panel,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx))),
                ))
            })
            // `FileViewerTab` saves with the chord alone; `DocDetail` has the button.
            .when(
                self.base.is_some() && !self.read_only() && self.source.look() == Look::Prose,
                |el| {
                    el.child(tracked(
                        "editor-save",
                        button("editor-save", "Save", Variant::Primary, Ground::Panel, cx)
                            .when(clean, |b| b.opacity(0.5).cursor_default())
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ))
                },
            );
        let conflict = self.conflict();
        let note = self.error().map(|e| {
            div()
                .flex_none()
                .p(zpx(12.0))
                .flex()
                .flex_col()
                .gap(zpx(6.0))
                .border_b_1()
                .border_color(t.edge)
                .child(
                    tracked(
                        "editor-error",
                        div().relative().typed(Type::Body).text_color(t.bad_ink),
                    )
                    .child(e.message.clone()),
                )
                .children(
                    e.remedy
                        .clone()
                        .map(|r| div().typed(Type::Body).text_color(t.ink_dim).child(r)),
                )
                .when(conflict, |el| {
                    el.child(
                        div().flex().child(tracked(
                            "editor-reload",
                            button(
                                "editor-reload",
                                "Reload from disk",
                                Variant::Subtle,
                                Ground::Panel,
                                cx,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.read(Then::Reload, window, cx),
                            )),
                        )),
                    )
                })
        });
        let body = match (&self.editor, &self.unreadable) {
            (Some(editor), _) => {
                let (read_only, look) = (self.read_only(), self.source.look());
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(tracked(
                        "editor-text",
                        div().relative().flex_1().min_w_0().h_full().child(
                            hyprlayer_ui::editor::editor(editor, read_only, look, cx)
                                .h(relative(1.)),
                        ),
                    ))
                    .children(self.preview.as_ref().map(|state| {
                        tracked(
                            "editor-preview",
                            div()
                                .id("editor-preview")
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .overflow_y_scroll()
                                .border_l_1()
                                .border_color(t.edge)
                                .px(zpx(24.0))
                                .py(zpx(16.0))
                                .child(hyprlayer_ui::markdown::view(state, cx)),
                        )
                    }))
                    .into_any_element()
            }
            (None, Some(_)) => div().flex_1().into_any_element(),
            (None, None) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .typed(Type::Ui)
                .text_color(t.ink_4)
                .child("Loading…")
                .into_any_element(),
        };
        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &Save, window, cx| this.save(window, cx)))
            .size_full()
            .flex()
            .flex_col()
            .child(header)
            .children(note)
            .child(body)
    }
}

/// `SaveStatus`: its own wording and marks, not the dump's.
pub fn save_status(status: &'static str, cx: &App) -> Div {
    let t = tokens(cx);
    let (text, color) = match status {
        "Read-only" => ("read-only", t.ink_dim),
        "Unsaved" => (status, t.warn_ink),
        "Saved" => (status, t.ok),
        _ => (status, t.ink_dim),
    };
    div()
        .relative()
        .flex()
        .items_center()
        .gap(zpx(4.0))
        .typed(Type::UiSm)
        .text_color(color)
        .when(status == "Unsaved", |d| {
            d.child(div().size(zpx(6.0)).rounded_full().bg(t.warn))
        })
        .when(status == "Saved", |d| d.child(icon(Key::Check, Size::Xs)))
        .child(text)
}
