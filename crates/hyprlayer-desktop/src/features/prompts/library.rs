//! `PromptLibrary.tsx`: the Workshop's Prompts section. The list, its filters, and the editor's
//! state. Edits save through the settings store; typing saves after a 600 ms pause.

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use hyprlayer_core::runtime::projects::ProjectView;
use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_ui::badge::{badge, Tone};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _, PROSE};
use serde_json::{json, Value};

use super::chord;
use super::model::{
    effective_builtin_body, first_line, is_builtin_modified, prompt_inputs, sanitize, slug,
    BuiltinId, Filter, BUILTIN_PROMPTS,
};
use super::parts::{chord_hint, icon_button, mac};
use super::preview::Preview;
use crate::connection::Notice;
use crate::format::plural;
use crate::services::Services;
use crate::workshop_state::toast::Toast;
use crate::workshop_state::WorkshopRequest;
use hyprlayer_ui::button::Btn;
use hyprlayer_ui::field::text_input;
use hyprlayer_ui::list_frame::frame;
use hyprlayer_ui::list_frame::list_card_row;
use hyprlayer_ui::list_frame::list_header;
use hyprlayer_ui::list_frame::nav_filter_row;
use hyprlayer_ui::list_frame::nav_group_label;
use hyprlayer_ui::list_frame::ListCard as Card;

const SAVE_DEBOUNCE: Duration = Duration::from_millis(600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selected {
    Builtin(BuiltinId),
    Custom(String),
}

impl Selected {
    pub fn key(&self) -> String {
        match self {
            Self::Builtin(id) => format!("builtin:{}", id.key()),
            Self::Custom(id) => format!("custom:{id}"),
        }
    }
}

/// What the editor's fields hold: one prompt, at one scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Builtin(BuiltinId),
    Custom { id: String, scope: Option<String> },
}

impl Target {
    /// The name and text the store holds for this target.
    pub fn read(&self, settings: &AppSettings) -> (String, String) {
        match self {
            Self::Builtin(id) => (
                id.def().name.into(),
                effective_builtin_body(settings, *id).into(),
            ),
            Self::Custom { id, scope } => settings
                .prompts
                .custom
                .iter()
                .find(|p| &p.id == id)
                .map(|p| {
                    let body = match scope {
                        Some(path) => p.overrides.get(path).cloned().unwrap_or_default(),
                        None => p.body.clone(),
                    };
                    (p.name.clone(), body)
                })
                .unwrap_or_default(),
        }
    }

    /// What the store will hold once `(name, body)` saves: a blank built-in is the stock text.
    fn stored(&self, name: &str, body: &str) -> (String, String) {
        match self {
            Self::Builtin(id) if body.trim().is_empty() => {
                (id.def().name.into(), id.stock().into())
            }
            Self::Builtin(id) => (id.def().name.into(), body.into()),
            Self::Custom { .. } => (name.into(), body.into()),
        }
    }

    pub fn apply(&self, settings: &mut AppSettings, name: &str, body: &str) {
        match self {
            Self::Builtin(id) => {
                settings
                    .prompts
                    .builtin_bodies
                    .insert(id.key().into(), body.into());
                sanitize(&mut settings.prompts);
            }
            Self::Custom { id, scope } => {
                if let Some(p) = settings.prompts.custom.iter_mut().find(|p| &p.id == id) {
                    p.name = name.into();
                    match scope {
                        Some(path) => {
                            p.overrides.insert(path.clone(), body.into());
                        }
                        None => p.body = body.into(),
                    }
                }
            }
        }
    }
}

pub(super) struct Recording {
    pub candidate: Option<String>,
    pub _intercept: Subscription,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Menu {
    Vars,
    Overrides,
    PreviewTarget,
}

pub struct PromptLibrary {
    pub services: Services,
    pub(super) filter: Filter,
    pub(super) selected: Selected,
    pub(super) scope: Option<String>,
    query: Entity<InputState>,
    pub(super) name: Entity<InputState>,
    pub(super) body: Entity<TextareaState>,
    loaded: Option<Target>,
    /// The store's `(name, body)` for `loaded` when last settled; a change is another writer's.
    seen: Option<(String, String)>,
    pending: Option<Task<()>>,
    /// The fields hold an edit the store dropped with the server gone.
    lost: bool,
    /// The link came back with an edit lost; it saves once the store has the server's copy again.
    reconnected: bool,
    pub(super) recording: Option<Recording>,
    pub(super) menu: Option<Menu>,
    pub(super) preview: Preview,
    pub(super) toast: Entity<Toast>,
    pub(super) importing: bool,
    pub(super) exporting: bool,
    pub(super) export: Option<Entity<super::share::ExportState>>,
    pub(super) import: Option<Entity<super::share::ImportState>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkshopRequest> for PromptLibrary {}

/// A new prompt's id; unique within one settings file is all it needs.
fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("p-{nanos:x}-{:x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

impl PromptLibrary {
    pub fn new(
        services: Services,
        toast: Entity<Toast>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Filter…"));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Prompt name"));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(8)
                .placeholder("What should the agent do when this prompt runs?")
        });
        let subscriptions = vec![
            cx.subscribe(&query, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&name, |this, _, event: &InputEvent, cx| {
                this.on_edit(event, cx)
            }),
            cx.subscribe(&body, |this, _, event: &InputEvent, cx| {
                this.on_edit(event, cx)
            }),
            cx.observe_in(&services.settings, window, |this, _, window, cx| {
                this.sync(window, cx)
            }),
            cx.observe(&services.workstreams, |_, _, cx| cx.notify()),
            cx.subscribe(&services.connection, |this, _, notice: &Notice, _| {
                this.reconnected |= this.lost && matches!(notice, Notice::Connected);
            }),
            // Leaving the section drops this view; a waiting edit still saves.
            cx.on_release(|this, cx| this.flush(cx)),
        ];
        let mut this = Self {
            services,
            filter: Filter::All,
            selected: Selected::Builtin(BuiltinId::Commit),
            scope: None,
            query,
            name,
            body,
            loaded: None,
            seen: None,
            pending: None,
            lost: false,
            reconnected: false,
            recording: None,
            menu: None,
            preview: Preview::default(),
            toast,
            importing: false,
            exporting: false,
            export: None,
            import: None,
            _subscriptions: subscriptions,
        };
        this.sync(window, cx);
        this
    }

    pub(super) fn settings(&self, cx: &App) -> Option<AppSettings> {
        self.services.settings.read(cx).view()
    }

    /// The store's copy with the waiting edit applied, as the webview's local copy reads.
    pub(super) fn drafted(&self, cx: &App) -> Option<AppSettings> {
        let mut settings = self.settings(cx)?;
        if let (Some(target), true) = (&self.loaded, self.pending.is_some() || self.lost) {
            let (name, body) = self.inputs(cx);
            target.apply(&mut settings, &name, &body);
        }
        Some(settings)
    }

    fn inputs(&self, cx: &App) -> (String, String) {
        (
            self.name.read(cx).value().to_string(),
            self.body.read(cx).value().to_string(),
        )
    }

    /// The selection, or Commit once its prompt is gone.
    pub(super) fn selection(&self, settings: &AppSettings) -> Selected {
        match &self.selected {
            Selected::Custom(id) if !settings.prompts.custom.iter().any(|p| &p.id == id) => {
                Selected::Builtin(BuiltinId::Commit)
            }
            s => s.clone(),
        }
    }

    pub(super) fn target(&self, settings: &AppSettings) -> Target {
        match self.selection(settings) {
            Selected::Builtin(id) => Target::Builtin(id),
            Selected::Custom(id) => Target::Custom {
                id,
                scope: self.scope.clone(),
            },
        }
    }

    pub(super) fn selected_prompt(&self, settings: &AppSettings) -> Option<CustomPrompt> {
        match self.selection(settings) {
            Selected::Custom(id) => settings.prompts.custom.iter().find(|p| p.id == id).cloned(),
            Selected::Builtin(_) => None,
        }
    }

    pub(super) fn projects(&self, cx: &App) -> Vec<ProjectView> {
        self.services
            .settings
            .read(cx)
            .bootstrap
            .read(cx)
            .last()
            .map(|b| b.projects.clone())
            .unwrap_or_default()
    }

    pub(super) fn project_name(&self, path: &str, cx: &App) -> String {
        self.projects(cx)
            .into_iter()
            .find(|p| p.path == path)
            .map(|p| p.mapped_name)
            .unwrap_or_else(|| {
                path.rsplit(['/', '\\'])
                    .find(|s| !s.is_empty())
                    .unwrap_or(path)
                    .to_string()
            })
    }

    /// Loads the fields when the target moved; otherwise takes another writer's change, unless an
    /// edit of ours is waiting or was lost with the server.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.settings(cx) else {
            return;
        };
        let target = self.target(&settings);
        let stored = target.read(&settings);
        if self.loaded.as_ref() != Some(&target) {
            self.flush(cx);
            self.set_inputs(&stored, window, cx);
            self.loaded = Some(target);
            self.seen = Some(stored);
            self.lost = false;
            cx.notify();
            return;
        }
        let store = self.services.settings.read(cx);
        if store.pending() > 0 {
            cx.notify();
            return;
        }
        let (name, body) = self.inputs(cx);
        let edited = target.stored(&name, &body) != stored;
        let unchanged = self.seen.as_ref() == Some(&stored);
        if !edited {
            self.lost = false;
        } else if unchanged && self.pending.is_none() && store.error.is_some() {
            self.lost = true;
        }
        if !unchanged {
            self.seen = Some(stored.clone());
            if self.pending.is_none() && !self.lost && edited {
                self.set_inputs(&stored, window, cx);
            }
        }
        let bootstrap = self.services.settings.read(cx).bootstrap.read(cx);
        let reread = bootstrap.settled() && bootstrap.error().is_none();
        if self.lost && self.reconnected && reread {
            self.reconnected = false;
            self.flush(cx);
        }
        cx.notify();
    }

    fn set_inputs(&mut self, (name, body): &(String, String), window: &mut Window, cx: &mut App) {
        if self.name.read(cx).value() != name.as_str() {
            self.name
                .update(cx, |s, cx| s.set_value(name.clone(), window, cx));
        }
        if self.body.read(cx).value() != body.as_str() {
            self.body
                .update(cx, |s, cx| s.set_value(body.clone(), window, cx));
        }
    }

    fn on_edit(&mut self, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => self.schedule(cx),
            InputEvent::Blur => self.flush(cx),
            _ => {}
        }
    }

    pub(super) fn schedule(&mut self, cx: &mut Context<Self>) {
        self.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.flush(cx));
        }));
        cx.notify();
    }

    /// Saves the waiting or lost edit now, if there is one.
    pub(super) fn flush(&mut self, cx: &mut App) {
        let lost = std::mem::take(&mut self.lost);
        if self.pending.take().is_none() && !lost {
            return;
        }
        let Some(target) = self.loaded.clone() else {
            return;
        };
        let (name, body) = self.inputs(cx);
        self.services.settings.update(cx, |s, cx| {
            s.save(move |settings| target.apply(settings, &name, &body), cx)
        });
    }

    /// An immediate write: the waiting edit lands first, in order.
    pub(super) fn save(
        &mut self,
        patch: impl Fn(&mut AppSettings) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.flush(cx);
        self.services.settings.update(cx, |s, cx| s.save(patch, cx));
        cx.notify();
    }

    pub(super) fn update_custom(
        &mut self,
        id: String,
        f: impl Fn(&mut CustomPrompt) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.save(
            move |s| {
                if let Some(p) = s.prompts.custom.iter_mut().find(|p| p.id == id) {
                    f(p);
                }
            },
            cx,
        );
    }

    /// `onSelect`: a new selection starts at Global with nothing open.
    pub fn select(&mut self, selected: Selected, window: &mut Window, cx: &mut Context<Self>) {
        self.flush(cx);
        self.selected = selected;
        self.scope = None;
        self.recording = None;
        self.menu = None;
        self.sync(window, cx);
    }

    pub(super) fn set_scope(
        &mut self,
        scope: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush(cx);
        self.scope = scope;
        self.menu = None;
        self.sync(window, cx);
    }

    pub fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = new_id();
        let prompt = CustomPrompt {
            id: id.clone(),
            name: "Untitled prompt".into(),
            ..CustomPrompt::default()
        };
        self.save(move |s| s.prompts.custom.push(prompt.clone()), cx);
        self.query.update(cx, |s, cx| s.set_value("", window, cx));
        self.filter = Filter::All;
        self.select(Selected::Custom(id), window, cx);
    }

    /// The custom prompts and built-ins as the list shows them, after filter and query.
    fn visible(&self, settings: &AppSettings, cx: &App) -> (Vec<BuiltinId>, Vec<CustomPrompt>) {
        let q = self.query.read(cx).value().trim().to_lowercase();
        let hit = |name: &str, body: &str| {
            q.is_empty() || name.to_lowercase().contains(&q) || body.to_lowercase().contains(&q)
        };
        let builtins = if self.filter == Filter::All {
            BUILTIN_PROMPTS
                .iter()
                .filter(|b| hit(b.name, effective_builtin_body(settings, b.id)))
                .map(|b| b.id)
                .collect()
        } else {
            Vec::new()
        };
        let custom = settings
            .prompts
            .custom
            .iter()
            .filter(|p| self.filter.keeps(p))
            .filter(|p| {
                let text = p
                    .overrides
                    .values()
                    .fold(p.body.clone(), |text, o| text + "\n" + o);
                hit(&p.name, &text)
            })
            .cloned()
            .collect();
        (builtins, custom)
    }

    /// `WorkshopNav`'s `action` slot.
    pub fn nav_action(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Some(
            Btn::new("prompt-library:new", "New prompt")
                .primary()
                .render(cx.listener(|this, _, window, cx| this.add(window, cx)), cx)
                .w_full()
                .justify_center()
                .into_any_element(),
        )
    }

    /// `WorkshopNav`'s `filters` slot.
    pub fn nav_filters(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let settings = self.drafted(cx)?;
        let custom = &settings.prompts.custom;
        let rows: Vec<AnyElement> = Filter::ALL
            .into_iter()
            .map(|f| {
                let n = match f {
                    Filter::All => BUILTIN_PROMPTS.len() + custom.len(),
                    f => custom.iter().filter(|p| f.keeps(p)).count(),
                };
                let id = format!("prompt-filter:{}", f.key());
                tracked(
                    id.clone(),
                    nav_filter_row(
                        SharedString::from(id),
                        f.label(),
                        Some(n),
                        None,
                        self.filter == f,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.set_filter(f, cx))),
                )
                .into_any_element()
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(zpx(2.0))
                .children(rows)
                .into_any_element(),
        )
    }

    fn render_list(&self, settings: &AppSettings, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let (builtins, custom) = self.visible(settings, cx);
        let shown = self.selection(settings).key();
        let overrides = &settings.keybindings.overrides;
        let header = list_header(
            format!(
                "{} · {}",
                self.filter.label(),
                plural((builtins.len() + custom.len()) as u64, "prompt")
            ),
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(zpx(2.0))
                    .child(tracked(
                        "prompt-library:import",
                        icon_button("prompt-library:import", hyprlayer_ui::icon::Key::Import, cx)
                            .when(!self.importing, |el| {
                                el.on_click(
                                    cx.listener(|this, _, window, cx| this.import(window, cx)),
                                )
                            }),
                    ))
                    .child(tracked(
                        "prompt-library:export",
                        icon_button("prompt-library:export", hyprlayer_ui::icon::Key::Export, cx)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_export(window, cx)),
                            ),
                    ))
                    .into_any_element(),
            ),
            cx,
        );
        let builtin_rows: Vec<AnyElement> = builtins
            .into_iter()
            .map(|id| {
                let b = id.def();
                let key = Selected::Builtin(id).key();
                let chord = chord::effective(overrides, b.command_id, mac());
                let badges = div()
                    .flex()
                    .items_center()
                    .gap(zpx(4.0))
                    .child(badge("Built-in", Tone::Dim, cx))
                    .when(is_builtin_modified(settings, id), |el| {
                        el.child(badge("Modified", Tone::Warn, cx))
                    })
                    .children(chord.as_deref().map(|c| chord_hint(c, cx)));
                let row_id = format!("prompt-row:{key}");
                tracked(
                    row_id.clone(),
                    list_card_row(
                        SharedString::from(row_id),
                        Card {
                            title: b.name.into(),
                            badges: Some(badges.into_any_element()),
                            description: Some(b.description.into()),
                            meta: Some(format!("{} stage", id.key()).into_any_element()),
                            ..Card::default()
                        },
                        shown == key,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(Selected::Builtin(id), window, cx)
                    })),
                )
                .into_any_element()
            })
            .collect();
        let custom_rows: Vec<AnyElement> = custom
            .iter()
            .map(|p| {
                let key = Selected::Custom(p.id.clone()).key();
                let inputs = prompt_inputs(&p.body).len() as u64;
                let n = p.overrides.len() as u64;
                let meta = format!(
                    "/{} · {}{}",
                    slug(&p.name),
                    plural(inputs, "input"),
                    if n > 0 {
                        format!(" · {}", plural(n, "override"))
                    } else {
                        String::new()
                    }
                );
                let badges = (p.chord.is_some() || p.pinned).then(|| {
                    div()
                        .flex()
                        .items_center()
                        .gap(zpx(4.0))
                        .children(p.chord.as_deref().map(|c| chord_hint(c, cx)))
                        .when(p.pinned, |el| el.child(badge("Pinned", Tone::Dim, cx)))
                        .into_any_element()
                });
                let row_id = format!("prompt-row:{key}");
                let id = p.id.clone();
                tracked(
                    row_id.clone(),
                    list_card_row(
                        SharedString::from(row_id),
                        Card {
                            title: p.name.clone().into(),
                            badges,
                            description: Some(first_line(&p.body).to_string().into()),
                            meta: Some(meta.into_any_element()),
                            ..Card::default()
                        },
                        shown == key,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(Selected::Custom(id.clone()), window, cx)
                    })),
                )
                .into_any_element()
            })
            .collect();
        let empty = settings.prompts.custom.is_empty().then(|| {
            div()
                .mx(zpx(2.0))
                .rounded(zpx(6.0))
                .border_1()
                .border_dashed()
                .border_color(t.edge)
                .px(zpx(10.0))
                .py(zpx(10.0))
                .typed(Type::Ui)
                .line_height(Type::Ui.leading(PROSE))
                .text_color(t.ink_dim)
                .child("No custom prompts yet.")
        });
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(
                div()
                    .flex_none()
                    .border_b_1()
                    .border_color(t.edge)
                    .p(zpx(12.0))
                    .child(tracked(
                        "prompt-library:filter",
                        div().relative().child(text_input(&self.query, cx)),
                    )),
            )
            .child(
                div()
                    .id("prompt-library-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(zpx(8.0))
                    .pt(zpx(8.0))
                    .pb(zpx(12.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(16.0))
                    .when(self.filter == Filter::All, |el| {
                        el.child(
                            div().child(nav_group_label("Built-in", None, cx)).child(
                                div().flex().flex_col().gap(zpx(2.0)).children(builtin_rows),
                            ),
                        )
                    })
                    .child(
                        div().child(nav_group_label("Custom", None, cx)).child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(zpx(2.0))
                                .children(custom_rows)
                                .children(empty),
                        ),
                    ),
            )
            .into_any_element()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let Some(settings) = self.drafted(cx) else {
            return json!({ "kind": "prompts", "loaded": false });
        };
        let (builtins, custom) = self.visible(&settings, cx);
        let rows: Vec<String> = builtins
            .into_iter()
            .map(|b| Selected::Builtin(b).key())
            .chain(custom.iter().map(|p| Selected::Custom(p.id.clone()).key()))
            .collect();
        let store = self.services.settings.read(cx);
        json!({
            "kind": "prompts",
            "loaded": true,
            "filter": self.filter.key(),
            "query": self.query.read(cx).value(),
            "rows": rows,
            "selected": self.selection(&settings).key(),
            "scope": self.scope,
            "editor": self.editor_dump(&settings, cx),
            "preview": self.preview.dump(),
            "pending": self.pending.is_some() || self.lost,
            "saving": store.pending(),
            "error": store.error.as_ref().map(|e| &e.message),
            "importing": self.importing,
            "exporting": self.exporting,
            "share": self.share_dump(cx),
        })
    }
}

impl Render for PromptLibrary {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // An import selects its first prompt from a callback that has no window to load it with.
        let moved = self
            .settings(cx)
            .is_some_and(|s| self.loaded.as_ref() != Some(&self.target(&s)));
        if moved {
            self.sync(window, cx);
        }
        let Some(settings) = self.drafted(cx) else {
            return tracked(
                "prompt-library",
                frame(list_header("All prompts", None, cx), div(), cx).relative(),
            );
        };
        let list = self.render_list(&settings, cx);
        let detail = self.render_detail(&settings, window, cx);
        tracked("prompt-library", frame(list, detail, cx).relative())
    }
}
