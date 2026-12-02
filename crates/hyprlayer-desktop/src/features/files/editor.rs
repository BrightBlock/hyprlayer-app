//! One text buffer over a server file, for the doc editor and the file viewer (`useDocSave`,
//! `FileViewerTab`). A save sends the mtime it read; a conflict keeps the buffer and offers
//! "Reload from disk"; an outside edit is adopted only while clean; a dirty buffer outlives its tab.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, relative, AnyView, App, AppContext as _, Context, Entity, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window,
};
use gpui_component::input::{EditorState, InputEvent};
use gpui_component::text::TextViewState;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::editor::Look;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::{rpc, Save};
use crate::connection::Notice;
use crate::error::UiError;
use crate::navigation::Services;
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
}

pub trait Source: 'static {
    /// For the grammar and the markdown check.
    fn path(&self) -> &str;
    fn read(&self, client: Arc<RpcClient>) -> Fetched<Base>;
    /// Writes `text` over `base`, sending the mtime `base` was read at.
    fn write(&self, client: Arc<RpcClient>, text: String, base: Base) -> Fetched<Base>;
    fn conflict(&self) -> &'static str;
    fn changed_by(&self, event: &RuntimeEvent, base: &Base) -> bool;
    /// The part the preview renders; `None` for a file that isn't markdown.
    fn preview<'a>(&self, text: &'a str) -> Option<&'a str>;
    fn look(&self) -> Look;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    Open,
    Reload,
    /// An outside edit, taken only while the buffer is clean.
    Adopt,
}

pub struct TextEditor {
    source: Rc<dyn Source>,
    services: Services,
    place: TabPlace,
    base: Option<Base>,
    editor: Option<Entity<EditorState>>,
    dirty: bool,
    saving: bool,
    reading: bool,
    /// A change landed while a read was in flight, so it reads once more.
    again: bool,
    just_saved: bool,
    flashes: u64,
    /// The last save's failure.
    error: Option<UiError>,
    /// The read that should have opened the buffer failed.
    unreadable: Option<UiError>,
    preview: Option<Entity<TextViewState>>,
    _notices: Subscription,
    _edits: Option<Subscription>,
}

impl TextEditor {
    pub fn new(
        source: Rc<dyn Source>,
        services: Services,
        place: TabPlace,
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
            saving: false,
            reading: false,
            again: false,
            just_saved: false,
            flashes: 0,
            error: None,
            unreadable: None,
            preview: None,
            _notices: notices,
            _edits: None,
        };
        this.read(Then::Open, window, cx);
        this
    }

    fn text(&self, cx: &App) -> String {
        self.editor
            .as_ref()
            .map(|e| e.read(cx).value().to_string())
            .unwrap_or_default()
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
            Notice::Runtime(event) => self
                .base
                .as_ref()
                .is_some_and(|base| self.source.changed_by(event, base)),
            Notice::Lost => false,
        };
        if !wanted {
            return;
        }
        if self.base.is_none() {
            self.read(Then::Open, window, cx);
        } else if !self.dirty && !self.saving {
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
        rpc(
            self,
            &self.services.clone(),
            move |client| source.read(client),
            move |this, result, window, cx| {
                this.reading = false;
                match (result, then) {
                    (Ok(base), Then::Open) => this.open(base, window, cx),
                    (Ok(base), Then::Reload) => this.replace(base, window, cx),
                    (Ok(base), Then::Adopt) => {
                        let moved = this.base.as_ref().is_some_and(|b| b.mtime != base.mtime);
                        if moved && !this.dirty && !this.saving {
                            this.replace(base, window, cx);
                        }
                    }
                    (Err(e), Then::Open) => this.unreadable = Some(e),
                    (Err(e), Then::Reload) => this.error = Some(e),
                    (Err(_), Then::Adopt) => {}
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
        let restored = cx
            .default_global::<Stash>()
            .0
            .remove(&base.id)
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
        if let Some(title) = base.title.clone() {
            kinds::update(
                &self.place,
                TabUpdate {
                    title: Some(title),
                    ..Default::default()
                },
                cx,
            );
        }
        self.unreadable = None;
        self.editor = Some(editor);
        self.base = Some(base);
        self.edited(cx);
    }

    /// Reload and adopt: the buffer becomes the file, edits and undo history gone.
    fn replace(&mut self, base: Base, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &self.editor {
            let text = base.text.clone();
            editor.update(cx, |e, cx| e.set_value(text, window, cx));
        }
        self.base = Some(base);
        self.error = None;
        self.edited(cx);
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        self.dirty = self.base.as_ref().is_some_and(|b| lf(&text) != lf(&b.text));
        if let Some((preview, shown)) = self.preview.clone().zip(self.source.preview(&text)) {
            let shown = shown.to_string();
            preview.update(cx, |p, cx| p.set_text(&shown, cx));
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

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(base) = self.base.clone() else {
            return;
        };
        if !self.dirty || self.saving || self.read_only() {
            return;
        }
        // `worktree_write_file` skips its conflict check for a zero mtime.
        if base.mtime <= 0.0 {
            self.error = Some(UiError {
                code: "unknown_mtime".into(),
                message: "This file's modification time is unknown, so saving could overwrite \
                          an edit made elsewhere."
                    .into(),
                remedy: Some("Reload it from disk, then save again.".into()),
            });
            cx.notify();
            return;
        }
        self.saving = true;
        cx.notify();
        let (source, text) = (self.source.clone(), self.text(cx));
        rpc(
            self,
            &self.services.clone(),
            move |client| source.write(client, text, base),
            |this, result, _, cx| {
                this.saving = false;
                match result {
                    Ok(base) => {
                        this.base = Some(base);
                        this.error = None;
                        this.flash(cx);
                        this.edited(cx);
                    }
                    Err(e) => this.error = Some(e),
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn flash(&mut self, cx: &mut Context<Self>) {
        self.flashes += 1;
        self.just_saved = true;
        let flash = self.flashes;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVED_FLASH).await;
            let _ = this.update(cx, |this, cx| {
                if this.flashes == flash {
                    this.just_saved = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `SaveStatus`.
    fn status(&self) -> Option<&'static str> {
        if self.read_only() {
            Some("Read-only")
        } else if self.saving {
            Some("Saving…")
        } else if self.dirty {
            Some("Unsaved")
        } else if self.just_saved {
            Some("Saved")
        } else {
            None
        }
    }

    pub fn dump(&self, cx: &App) -> Value {
        json!({
            "label": self.base.as_ref().map(|b| &b.label),
            "loaded": self.base.is_some(),
            "text": self.editor.as_ref().map(|_| self.text(cx)),
            "dirty": self.dirty,
            "saving": self.saving,
            "status": self.status(),
            "readOnly": self.read_only(),
            "error": self.error.as_ref().or(self.unreadable.as_ref()).map(|e| json!({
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
        let clean = !self.dirty || self.saving || self.read_only();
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
            .children(self.status().map(|s| {
                // `SaveStatus`: its own wording and marks, not the dump's.
                let (text, color) = match s {
                    "Read-only" => ("read-only", t.ink_dim),
                    "Unsaved" => (s, t.warn_ink),
                    "Saved" => (s, t.ok),
                    _ => (s, t.ink_dim),
                };
                tracked(
                    "editor-status",
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .gap(zpx(4.0))
                        .typed(Type::UiSm)
                        .text_color(color)
                        .when(s == "Unsaved", |d| {
                            d.child(div().size(zpx(6.0)).rounded_full().bg(t.warn))
                        })
                        .when(s == "Saved", |d| d.child(icon(Key::Check, Size::Xs)))
                        .child(text),
                )
            }))
            .when(self.markdown(), |el| {
                let label = if self.preview.is_some() {
                    "Edit raw"
                } else {
                    "Preview"
                };
                el.child(tracked(
                    "editor-preview-toggle",
                    button("editor-preview-toggle", label, Variant::Subtle, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx))),
                ))
            })
            // `FileViewerTab` saves with the chord alone; `DocDetail` has the button.
            .when(
                self.base.is_some() && !self.read_only() && self.source.look() == Look::Prose,
                |el| {
                    el.child(tracked(
                        "editor-save",
                        button("editor-save", "Save", Variant::Primary, cx)
                            .when(clean, |b| b.opacity(0.5).cursor_default())
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ))
                },
            );
        let conflict = self.source.conflict();
        let note = self.error.as_ref().or(self.unreadable.as_ref()).map(|e| {
            let offers_reload = e.code == conflict;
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
                .when(offers_reload, |el| {
                    el.child(div().flex().child(tracked(
                        "editor-reload",
                        button("editor-reload", "Reload from disk", Variant::Subtle, cx).on_click(
                            cx.listener(|this, _, window, cx| this.read(Then::Reload, window, cx)),
                        ),
                    )))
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
                                .child(hyprlayer_ui::markdown::view(state, cx).stream_fade(false)),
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
