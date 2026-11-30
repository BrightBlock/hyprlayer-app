//! The agent library (`src/features/agents/`): the Workshop's Your agents and System agents.

mod editor;
pub mod model;
mod parts;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Point, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window,
};
use gpui_component::input::{Input, InputEvent, InputState, TextareaState};
use gpui_component::WindowExt as _;
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::agents::{AgentContextFile, AgentFile, AgentMcpServer, AgentOverlay};
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::settings::{AgentLibrarySettings, AppSettings};
use hyprlayer_core::skills::AgentSkill;
use hyprlayer_proto::WireError;
use hyprlayer_ui::button::{button, Variant};
use hyprlayer_ui::dialog::{sized, Size};
use hyprlayer_ui::icon::{icon, Key, Size as IconSize};
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use self::model::{
    agent_meta, agent_rows, claude_models, dirty, duplicate_agent, folder_list, is_draft,
    is_managed, new_agent, overlay_for, saved_library, short_description, stages_for_phase,
    system_folder_of, AgentRow, Draft, EditorTab, Folders, ModelOption, Working, NEW_AGENT_PATH,
};
pub use self::model::{is_system, visible_agents, AgentTab};
use self::parts::{
    badge, context_menu, empty_state, folder_color, menu_item, toast_card, ComboEvent, FolderCombo,
    Toast, Tone, TOAST_MS,
};
use crate::error::UiError;
use crate::features::plan::widgets::toggle;
use crate::features::workshop::chrome::{
    frame, list_card_row, list_header, nav_filter_row, nav_group_label, Card,
};
use crate::features::workshop::{Scope, WorkshopRequest};
use crate::query::{fetch, Query};
use crate::services::Services;

type ScopeRead<T> = Entity<Query<Option<String>, Vec<T>>>;

/// What the editor reads for the scope beside the agents themselves.
struct Reads {
    context: ScopeRead<AgentContextFile>,
    mcp: ScopeRead<AgentMcpServer>,
    skills: ScopeRead<AgentSkill>,
}

impl Reads {
    fn new(services: &Services, project: Option<String>, cx: &mut Context<AgentLibrary>) -> Self {
        Self {
            context: services.query(
                project.clone(),
                &[],
                fetch(|c: Arc<RpcClient>, p: Option<String>| async move {
                    c.agent_context_files(p).await
                }),
                cx,
            ),
            mcp: services.query(
                project.clone(),
                &[],
                fetch(|c: Arc<RpcClient>, p: Option<String>| async move {
                    c.agent_mcp_servers(p).await
                }),
                cx,
            ),
            skills: services.query(
                project,
                &[],
                fetch(
                    |c: Arc<RpcClient>, p: Option<String>| async move { c.agent_skills(p).await },
                ),
                cx,
            ),
        }
    }
}

/// The open context menu and where it was asked for.
#[derive(Clone, Debug)]
enum Menu {
    Agent { path: String, at: Point<Pixels> },
    Folder { folder: String, at: Point<Pixels> },
    Editor { at: Point<Pixels> },
}

impl Menu {
    fn kind(&self) -> &'static str {
        match self {
            Self::Agent { .. } => "agent",
            Self::Folder { .. } => "folder",
            Self::Editor { .. } => "editor",
        }
    }
}

/// An editor text field; a rule's pattern is keyed by the rule's id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Field {
    Name,
    Description,
    Prompt,
    Rule(String),
}

enum FieldState {
    Line(Entity<InputState>),
    Area(Entity<TextareaState>),
}

/// What the list column shows, worked out once per render from the scope and the library.
struct Listing<'a> {
    library: AgentLibrarySettings,
    in_scope: Vec<&'a AgentFile>,
    visible: Vec<&'a AgentFile>,
    folders: Vec<String>,
    resolver: Folders,
}

pub struct AgentLibrary {
    pub services: Services,
    pub scope: Scope,
    pub tab: AgentTab,
    /// The agent shown in the editor, by its file path, or `NEW_AGENT_PATH`.
    pub selected: Option<String>,
    editor_tab: EditorTab,
    /// The nav's folder filter.
    folder: Option<String>,
    draft: Option<Draft>,
    /// The Default agent toggle's unsaved value.
    default_intent: Option<bool>,
    search: Entity<InputState>,
    reads: Reads,
    probe: Entity<Query<(), ClaudeProbe>>,
    saving: bool,
    menu: Option<Menu>,
    toast: Option<Toast>,
    shown: u64,
    fields: HashMap<Field, (FieldState, Subscription)>,
    folder_combo: Option<(Entity<FolderCombo>, Subscription)>,
    _agents: Subscription,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkshopRequest> for AgentLibrary {}

fn no_agents_dir() -> WireError {
    WireError {
        code: "no_agents_dir".into(),
        message: "No .claude/agents directory for that scope.".into(),
        remedy: None,
        stale_transcript: None,
    }
}

fn agents_label(n: usize) -> &'static str {
    if n == 1 {
        "agent"
    } else {
        "agents"
    }
}

impl AgentLibrary {
    pub fn new(
        services: Services,
        scope: Scope,
        tab: AgentTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter…"));
        let reads = Reads::new(&services, scope.project.clone(), cx);
        let probe = services.query(
            (),
            &[],
            fetch(|c: Arc<RpcClient>, ()| async move { c.claude_probe().await }),
            cx,
        );
        let subscriptions = vec![
            cx.observe(&services.settings, |_, _, cx| cx.notify()),
            cx.observe(&probe, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        let agents = cx.observe(&scope.agents, |_, _, cx| cx.notify());
        let mut this = Self {
            services,
            scope,
            tab,
            selected: None,
            editor_tab: EditorTab::default(),
            folder: None,
            draft: None,
            default_intent: None,
            search,
            reads,
            probe,
            saving: false,
            menu: None,
            toast: None,
            shown: 0,
            fields: HashMap::new(),
            folder_combo: None,
            _agents: agents,
            _subscriptions: subscriptions,
        };
        this.observe_reads(cx);
        this
    }

    fn observe_reads(&mut self, cx: &mut Context<Self>) {
        self._subscriptions.truncate(3);
        self._subscriptions.extend([
            cx.observe(&self.reads.context, |_, _, cx| cx.notify()),
            cx.observe(&self.reads.mcp, |_, _, cx| cx.notify()),
            cx.observe(&self.reads.skills, |_, _, cx| cx.notify()),
        ]);
    }

    /// The scope changed: `onProject` clears the selected agent and its editor tab.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self._agents = cx.observe(&scope.agents, |_, _, cx| cx.notify());
        self.reads = Reads::new(&self.services, scope.project.clone(), cx);
        self.observe_reads(cx);
        self.scope = scope;
        self.select(None, cx);
    }

    /// `onSelect`; the page calls it for `WorkshopRequest::OpenAgent`. A new agent opens blank.
    pub fn select(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if path.is_none() {
            self.editor_tab = EditorTab::Setup;
        }
        self.default_intent = None;
        self.menu = None;
        self.clear_fields();
        let fresh = path.as_deref() == Some(NEW_AGENT_PATH) && self.live_draft().is_none();
        self.selected = path;
        if fresh {
            self.draft = Some(Draft::new(Working {
                agent: new_agent(self.new_source()),
                overlay: AgentOverlay::default(),
            }));
        }
        cx.notify();
    }

    fn new_source(&self) -> &'static str {
        if self.scope.project.is_some() {
            "project"
        } else {
            "user"
        }
    }

    fn clear_fields(&mut self) {
        self.fields.clear();
        self.folder_combo = None;
    }

    fn agents<'a>(&self, cx: &'a App) -> &'a [AgentFile] {
        self.scope
            .agents
            .read(cx)
            .last()
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn library(&self, cx: &App) -> AgentLibrarySettings {
        self.services
            .settings
            .read(cx)
            .view()
            .map(|s| s.agents)
            .unwrap_or_default()
    }

    fn catalog(&self, cx: &App) -> Vec<ModelOption> {
        claude_models(self.probe.read(cx).last().map(|p| p.models.as_slice()))
    }

    fn project_name(&self) -> Option<String> {
        self.scope
            .project
            .as_deref()
            .map(|p| crate::features::plan::doc::basename(p).to_string())
    }

    fn live_draft(&self) -> Option<&Draft> {
        let selected = self.selected.as_deref()?;
        self.draft
            .as_ref()
            .filter(|d| d.now.agent.path == selected || selected == NEW_AGENT_PATH)
    }

    /// The editor's agent as edited, and as it opened: the draft, else the stored file.
    fn working(&self, library: &AgentLibrarySettings, cx: &App) -> Option<(Working, Working)> {
        if let Some(draft) = self.live_draft() {
            return Some((draft.now.clone(), draft.base.clone()));
        }
        let selected = self.selected.as_deref()?;
        let stored = self.agents(cx).iter().find(|a| a.path == selected)?;
        let working = Working {
            agent: stored.clone(),
            overlay: overlay_for(library, &stored.path),
        };
        Some((working.clone(), working))
    }

    fn is_default(&self, agent: &AgentFile, library: &AgentLibrarySettings) -> bool {
        self.default_intent
            .unwrap_or_else(|| library.default_agent.as_deref() == Some(agent.path.as_str()))
    }

    fn is_dirty(&self, now: &Working, base: &Working, library: &AgentLibrarySettings) -> bool {
        let stored_default = library.default_agent.as_deref() == Some(now.agent.path.as_str());
        dirty(
            now,
            base,
            self.default_intent.is_some_and(|d| d != stored_default),
        )
    }

    /// `patchDraft`: the first edit starts a draft from what the editor shows.
    fn patch(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Working)) {
        let library = self.library(cx);
        let mut draft = match self.live_draft() {
            Some(d) => d.clone(),
            None => match self.working(&library, cx) {
                Some((now, base)) => Draft { base, now },
                None => return,
            },
        };
        f(&mut draft.now);
        self.draft = Some(draft);
        cx.notify();
    }

    fn write_library(
        &mut self,
        cx: &mut Context<Self>,
        f: impl Fn(&mut AgentLibrarySettings) + 'static,
    ) {
        self.services.settings.update(cx, |s, cx| {
            s.save(
                move |settings: &mut AppSettings| f(&mut settings.agents),
                cx,
            )
        });
    }

    fn refetch(&mut self, cx: &mut Context<Self>) {
        self.scope.agents.update(cx, |q, cx| q.invalidate(cx));
    }

    fn show(&mut self, title: &str, message: String, bad: bool, cx: &mut Context<Self>) {
        self.shown += 1;
        let shown = self.shown;
        self.toast = Some(Toast {
            title: title.into(),
            message,
            bad,
            shown,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(TOAST_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.toast.as_ref().is_some_and(|t| t.shown == shown) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn flash(&mut self, message: String, cx: &mut Context<Self>) {
        self.show("Agents", message, false, cx);
    }

    fn fail(&mut self, title: &str, error: &UiError, cx: &mut Context<Self>) {
        let message = match &error.remedy {
            Some(remedy) => format!("{} — {remedy}", error.message),
            None => error.message.clone(),
        };
        self.show(title, message, true, cx);
    }

    fn open_draft(
        &mut self,
        agent: AgentFile,
        overlay: AgentOverlay,
        path: String,
        cx: &mut Context<Self>,
    ) {
        self.draft = Some(Draft::new(Working { agent, overlay }));
        self.clear_fields();
        self.selected = Some(path);
        self.editor_tab = EditorTab::Setup;
        self.menu = None;
        cx.notify();
    }

    /// `createAgent`; from System agents it moves to Your agents first, as `onSection` does.
    fn create_agent(&mut self, category: Option<String>, cx: &mut Context<Self>) {
        self.default_intent = None;
        if self.tab == AgentTab::System {
            cx.emit(WorkshopRequest::OpenAgent {
                path: NEW_AGENT_PATH.into(),
                tab: AgentTab::Yours,
            });
            return;
        }
        let mut blank = new_agent(self.new_source());
        blank.category = category;
        self.open_draft(blank, AgentOverlay::default(), NEW_AGENT_PATH.into(), cx);
    }

    fn open_agent(&mut self, path: String, cx: &mut Context<Self>) {
        self.default_intent = None;
        self.select(Some(path), cx);
    }

    /// `onBack`: Cancel drops the draft and closes the editor.
    fn back(&mut self, cx: &mut Context<Self>) {
        self.draft = None;
        self.select(None, cx);
    }

    fn set_editor_tab(&mut self, tab: EditorTab, cx: &mut Context<Self>) {
        self.editor_tab = tab;
        cx.notify();
    }

    fn set_folder(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        self.folder = folder;
        cx.notify();
    }

    /// `save`: a new or shipped agent gets a path first; a moved one leaves its old file.
    fn save(&mut self, cx: &mut Context<Self>) {
        let library = self.library(cx);
        let Some((now, base)) = self.working(&library, cx) else {
            return;
        };
        if self.saving
            || is_managed(&now.agent)
            || now.agent.name.trim().is_empty()
            || !self.is_dirty(&now, &base, &library)
        {
            return;
        }
        let is_default = self.is_default(&now.agent, &library);
        let project = self.scope.project.clone();
        self.saving = true;
        cx.notify();
        let next = now.clone();
        self.services.call(
            move |c| async move {
                let agent = next.agent;
                let mut path = agent.path.clone();
                if path.is_empty() || (is_system(&agent) && !agent.modified) {
                    let source = if agent.source == "project" {
                        "project"
                    } else {
                        "user"
                    };
                    path = c
                        .new_agent_file_path(agent.name.clone(), source.into(), project)
                        .await?
                        .ok_or_else(no_agents_dir)?;
                }
                let saved = c
                    .save_agent_file(AgentFile {
                        path: path.clone(),
                        ..agent.clone()
                    })
                    .await?;
                if !agent.path.is_empty() && agent.path != path && !is_system(&agent) {
                    c.delete_agent_file(agent.path.clone()).await?;
                }
                Ok(saved)
            },
            move |this, result, cx| {
                this.saving = false;
                match result {
                    Ok(saved) => {
                        let (from, to) = (now.agent.path.clone(), saved.path.clone());
                        let overlay = now.overlay.clone();
                        this.write_library(cx, move |library| {
                            saved_library(library, &from, &to, overlay.clone(), is_default)
                        });
                        this.draft = None;
                        this.refetch(cx);
                        this.flash(format!("“{}” saved", saved.name), cx);
                        this.select(None, cx);
                    }
                    Err(e) => this.fail("Save failed", &e, cx),
                }
                cx.notify();
            },
            cx,
        );
    }

    /// `remove`: deletes each file; a modified system agent goes back to its shipped one.
    fn remove(&mut self, batch: Vec<AgentFile>, cx: &mut Context<Self>) {
        let paths: Vec<String> = batch.iter().map(|a| a.path.clone()).collect();
        let call_paths = paths.clone();
        self.services.call(
            move |c| async move {
                for path in call_paths {
                    c.delete_agent_file(path).await?;
                }
                Ok(())
            },
            move |this, result, cx| match result {
                Ok(()) => {
                    let gone = paths.clone();
                    this.write_library(cx, move |library| {
                        for path in &gone {
                            library.overlays.remove(path);
                        }
                    });
                    this.refetch(cx);
                    if this.selected.as_ref().is_some_and(|s| paths.contains(s)) {
                        this.select(None, cx);
                    }
                    let n = paths.len();
                    this.flash(format!("Deleted {n} {}", agents_label(n)), cx);
                }
                Err(e) => this.fail("Delete failed", &e, cx),
            },
            cx,
        );
    }

    fn duplicate(&mut self, agent: AgentFile, cx: &mut Context<Self>) {
        let project = self.scope.project.clone();
        self.services.call(
            move |c| async move {
                let copy = duplicate_agent(&agent);
                let path = c
                    .new_agent_file_path(copy.name.clone(), copy.source.clone(), project)
                    .await?
                    .ok_or_else(no_agents_dir)?;
                c.save_agent_file(AgentFile { path, ..copy }).await?;
                Ok(1usize)
            },
            |this, result, cx| match result {
                Ok(n) => {
                    this.refetch(cx);
                    this.flash(format!("Duplicated {n} {}", agents_label(n)), cx);
                }
                Err(e) => this.fail("Duplicate failed", &e, cx),
            },
            cx,
        );
    }

    /// `moveToFolder`: a system agent's folder is an overlay; yours travels in its file.
    fn move_to_folder(&mut self, agent: AgentFile, folder: String, cx: &mut Context<Self>) {
        let label = match folder.trim() {
            "" => "no folder".to_string(),
            f => f.to_string(),
        };
        if is_system(&agent) {
            let path = agent.path.clone();
            self.write_library(cx, move |library| {
                let mut overlay = overlay_for(library, &path);
                overlay.folder = folder.clone();
                library.overlays.insert(path.clone(), overlay);
            });
            self.refetch(cx);
            self.flash(format!("Moved to {label}"), cx);
            return;
        }
        let category = Some(folder.trim().to_string()).filter(|f| !f.is_empty());
        let path = agent.path.clone();
        self.services.call(
            move |c| async move { c.save_agent_file(AgentFile { category, ..agent }).await },
            move |this, result, cx| {
                match result {
                    Ok(_) => {
                        this.write_library(cx, move |library| {
                            if let Some(legacy) = library.overlays.get_mut(&path) {
                                legacy.folder.clear();
                            }
                        });
                        this.flash(format!("Moved to {label}"), cx);
                    }
                    Err(e) => this.fail("Move failed", &e, cx),
                }
                this.refetch(cx);
            },
            cx,
        );
    }

    fn export(&mut self, agent: AgentFile, cx: &mut Context<Self>) {
        let overlay = overlay_for(&self.library(cx), &agent.path);
        self.services.call(
            move |c| async move { c.export_agent_file(agent, overlay).await },
            |this, result, cx| match result {
                Ok(path) => this.flash(format!("Exported to {path}"), cx),
                Err(e) => this.fail("Export failed", &e, cx),
            },
            cx,
        );
    }

    /// `onReset`: only a modified shipped agent has a copy to remove.
    fn reset(&mut self, agent: AgentFile, cx: &mut Context<Self>) {
        if !is_managed(&agent) && agent.modified {
            self.remove(vec![agent], cx);
        } else {
            self.flash("This agent is already the shipped version".into(), cx);
        }
    }

    fn set_default(&mut self, path: String, cx: &mut Context<Self>) {
        self.write_library(cx, move |library| {
            library.default_agent = Some(path.clone())
        });
        self.flash("Default agent updated".into(), cx);
    }

    fn toggle_folder(&mut self, name: String, cx: &mut Context<Self>) {
        self.write_library(cx, move |library| {
            if let Some(i) = library.closed_folders.iter().position(|f| *f == name) {
                library.closed_folders.remove(i);
            } else {
                library.closed_folders.push(name.clone());
            }
        });
    }

    fn create_folder(&mut self, name: String, cx: &mut Context<Self>) {
        let folder = name.clone();
        self.write_library(cx, move |library| library.folders.push(folder.clone()));
        self.flash(format!("Folder “{name}” created"), cx);
    }

    fn delete_folder(&mut self, name: String, cx: &mut Context<Self>) {
        let folder = name.clone();
        self.write_library(cx, move |library| {
            library.folders.retain(|f| *f != folder);
            library.closed_folders.retain(|f| *f != folder);
        });
        self.flash(format!("Folder “{name}” deleted"), cx);
    }

    fn agent_at(&self, path: &str, cx: &App) -> Option<AgentFile> {
        self.agents(cx).iter().find(|a| a.path == path).cloned()
    }

    fn listing<'a>(&self, all: &'a [AgentFile], cx: &App) -> Listing<'a> {
        let library = self.library(cx);
        let project_scope = self.scope.project.is_some();
        let search = self.search.read(cx).value().to_string();
        let in_scope = visible_agents(all, self.tab, project_scope, "");
        let visible = if search.trim().is_empty() {
            in_scope.clone()
        } else {
            visible_agents(all, self.tab, project_scope, &search)
        };
        let resolver = match self.tab {
            AgentTab::Yours => Folders::Yours {
                group_uncategorized: library.group_uncategorized,
            },
            AgentTab::System => Folders::System,
        };
        let folders = folder_list(&in_scope, &library, resolver);
        Listing {
            library,
            in_scope,
            visible,
            folders,
            resolver,
        }
    }

    /// `WorkshopNav`'s `action` slot, above the scope picker.
    pub fn nav_action(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.agents_loaded(cx)?;
        let folder = self.folder.clone();
        Some(
            tracked(
                "agent-new",
                button("agent-new", "New agent", Variant::Primary, cx)
                    .w_full()
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.create_agent(folder.clone(), cx)),
                    ),
            )
            .into_any_element(),
        )
    }

    fn agents_loaded(&self, cx: &App) -> Option<()> {
        let loaded = self.scope.agents.read(cx).last().is_some()
            && self.services.settings.read(cx).view().is_some();
        loaded.then_some(())
    }

    /// `AgentNavFilters` in `WorkshopNav`'s `filters` slot.
    pub fn nav_filters(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.agents_loaded(cx)?;
        let all = self.agents(cx).to_vec();
        let listing = self.listing(&all, cx);
        let mut counts: HashMap<String, usize> = HashMap::new();
        for a in &listing.in_scope {
            let f = listing.resolver.of(a, &listing.library);
            if !f.is_empty() {
                *counts.entry(f).or_default() += 1;
            }
        }
        let total = listing.in_scope.len();
        let group = listing.library.group_uncategorized;
        let mut rows = vec![tracked(
            "agent-filter-all",
            nav_filter_row(
                "agent-filter-all",
                "All",
                Some(total),
                None,
                self.folder.is_none(),
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.set_folder(None, cx))),
        )
        .into_any_element()];
        for f in &listing.folders {
            let id = format!("agent-filter:{f}");
            let (pick, menu) = (f.clone(), f.clone());
            rows.push(
                tracked(
                    id.clone(),
                    nav_filter_row(
                        SharedString::from(id),
                        f.clone(),
                        Some(counts.get(f).copied().unwrap_or(0)),
                        Some(folder_color(f, cx)),
                        self.folder.as_deref() == Some(f.as_str()),
                        cx,
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_folder(Some(pick.clone()), cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            this.menu = Some(Menu::Folder {
                                folder: menu.clone(),
                                at: e.position,
                            });
                            cx.notify();
                        }),
                    ),
                )
                .into_any_element(),
            );
        }
        let t = tokens(cx);
        Some(
            div()
                .child(nav_group_label("Folders", None, cx))
                .child(div().flex().flex_col().gap(px(2.0)).children(rows))
                .when(self.tab == AgentTab::Yours, |el| {
                    el.child(
                        div()
                            .mt(px(8.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .typed(Type::Body)
                            .text_color(t.ink)
                            .child("Group by stage")
                            .child(toggle("agent-group-toggle", group, true, cx).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.write_library(cx, move |library| {
                                        library.group_uncategorized = !group
                                    })
                                }),
                            )),
                    )
                })
                .into_any_element(),
        )
    }

    fn dot_color(&self, agent: &AgentFile, listing: &Listing, cx: &App) -> gpui::Hsla {
        let overlay = overlay_for(&listing.library, &agent.path);
        if is_draft(agent, &overlay) {
            return tokens(cx).warn;
        }
        let resolver = if is_system(agent) {
            Folders::System
        } else {
            listing.resolver
        };
        folder_color(&resolver.of(agent, &listing.library), cx)
    }

    /// `AgentCard`.
    fn card(
        &self,
        agent: &AgentFile,
        listing: &Listing,
        catalog: &[ModelOption],
        selected: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let library = &listing.library;
        let system = is_system(agent);
        let meta = agent_meta(agent, catalog);
        let mut badges = Vec::new();
        if library.default_agent.as_deref() == Some(agent.path.as_str()) {
            badges.push(badge("Default", Tone::Accent, cx));
        }
        if is_draft(agent, &overlay_for(library, &agent.path)) {
            badges.push(badge("Draft", Tone::Warn, cx));
        }
        if system && self.tab != AgentTab::System {
            badges.push(badge("System", Tone::Dim, cx));
        }
        if is_managed(agent) {
            badges.push(badge("Read-only", Tone::Dim, cx));
        }
        let meta = match (&agent.plugin, system) {
            (Some(plugin), true) => format!("{plugin} · {meta}"),
            _ => meta,
        };
        let id = format!("agent-row:{}", agent.path);
        let (open, menu) = (agent.path.clone(), agent.path.clone());
        let dot = self.dot_color(agent, listing, cx);
        tracked(
            id.clone(),
            list_card_row(
                SharedString::from(id),
                Card {
                    title: if agent.name.is_empty() {
                        "untitled".into()
                    } else {
                        agent.name.clone().into()
                    },
                    badges: (!badges.is_empty()).then(|| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .children(badges)
                            .into_any_element()
                    }),
                    description: Some(short_description(&agent.description).into()),
                    meta: Some(meta.into_any_element()),
                    leading: Some(
                        div()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(dot)
                            .into_any_element(),
                    ),
                    trailing: None,
                },
                selected == Some(agent.path.as_str()),
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.open_agent(open.clone(), cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.menu = Some(Menu::Agent {
                        path: menu.clone(),
                        at: e.position,
                    });
                    cx.notify();
                }),
            ),
        )
        .into_any_element()
    }

    /// `FolderRow`.
    fn folder_row(
        &self,
        folder: &str,
        count: usize,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = tokens(cx);
        let id = format!("agent-group:{folder}");
        let (toggle_name, menu) = (folder.to_string(), folder.to_string());
        tracked(
            id.clone(),
            div()
                .id(SharedString::from(id))
                .relative()
                .w_full()
                .flex()
                .items_center()
                .gap(px(8.0))
                .rounded(px(6.0))
                .px(px(10.0))
                .py(px(8.0))
                .typed(Type::Body)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.4)))
                .on_click(
                    cx.listener(move |this, _, _, cx| this.toggle_folder(toggle_name.clone(), cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        this.menu = Some(Menu::Folder {
                            folder: menu.clone(),
                            at: e.position,
                        });
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(folder_color(folder, cx))
                        .child(icon(
                            if open { Key::FolderOpen } else { Key::Folder },
                            IconSize::Sm,
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(t.ink)
                        .child(folder.to_string()),
                )
                .child(
                    div()
                        .flex_none()
                        .typed(Type::Ui)
                        .opacity(0.7)
                        .child(count.to_string()),
                ),
        )
        .into_any_element()
    }

    /// `AgentList`.
    fn render_list(&mut self, selected: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let all = self.agents(cx).to_vec();
        let listing = self.listing(&all, cx);
        let catalog = self.catalog(cx);
        let search = self.search.read(cx).value().trim().to_string();
        let project_scope = self.scope.project.is_some();
        let folder = self.folder.clone();
        let flat: Vec<&AgentFile> = match &folder {
            Some(f) => listing
                .visible
                .iter()
                .copied()
                .filter(|a| listing.resolver.of(a, &listing.library) == *f)
                .collect(),
            None => Vec::new(),
        };
        let closed: BTreeSet<String> = listing.library.closed_folders.iter().cloned().collect();
        let keep_empty: BTreeSet<String> = if !search.is_empty() || self.tab != AgentTab::Yours {
            BTreeSet::new()
        } else {
            listing.library.folders.iter().cloned().collect()
        };
        let rows = agent_rows(
            &listing.visible,
            &listing.folders,
            &closed,
            |a| listing.resolver.of(a, &listing.library),
            &keep_empty,
        );
        let system_in_folder: Vec<&AgentFile> = match (&folder, self.tab) {
            (Some(f), AgentTab::Yours) => {
                visible_agents(&all, AgentTab::System, project_scope, &search)
                    .into_iter()
                    .filter(|a| system_folder_of(a, &listing.library) == *f)
                    .collect()
            }
            _ => Vec::new(),
        };
        let total = if folder.is_some() {
            flat.len()
        } else {
            listing.visible.len()
        };
        let empty = if folder.is_some() {
            flat.is_empty()
        } else {
            rows.is_empty()
        };
        let loading = !self.scope.agents.read(cx).settled();
        let place = folder.clone().unwrap_or_else(|| "All folders".into());
        let header = match self.tab {
            AgentTab::System => format!("{place} · {total} system agents"),
            AgentTab::Yours => {
                let stages = folder.as_deref().map(stages_for_phase).unwrap_or_default();
                let stage = if stages.is_empty() {
                    String::new()
                } else {
                    format!(" · stage: {}", stages.join(", "))
                };
                format!("{place} · {total} of your agents{stage}")
            }
        };
        let new_folder = (self.tab == AgentTab::Yours).then(|| {
            tracked(
                "agent-new-folder",
                div()
                    .id("agent-new-folder")
                    .relative()
                    .size(px(24.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder_dialog(window, cx)))
                    .child(icon(Key::Folder, IconSize::Sm)),
            )
            .into_any_element()
        });
        let mut items: Vec<AnyElement> = Vec::new();
        if folder.is_some() {
            for agent in &flat {
                items.push(self.card(agent, &listing, &catalog, selected, cx));
            }
        } else {
            for row in &rows {
                match row {
                    AgentRow::Group {
                        folder,
                        count,
                        open,
                    } => items.push(self.folder_row(folder, *count, *open, cx)),
                    AgentRow::Agent { agent, indented } => {
                        let card = self.card(agent, &listing, &catalog, selected, cx);
                        // Centres the child's dot under the folder icon: 10 + 7 - (1 + 10 + 3).
                        items.push(
                            div()
                                .when(*indented, |el| el.pl(px(3.0)))
                                .child(card)
                                .into_any_element(),
                        );
                    }
                }
            }
        }
        if empty && !loading {
            let text = if !search.is_empty() {
                format!("No agents match “{search}”")
            } else if self.tab == AgentTab::System {
                "No system agents".into()
            } else {
                "No agents yet".into()
            };
            items.push(
                tracked(
                    "agent-list-empty",
                    div()
                        .relative()
                        .mx(px(2.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_dashed()
                        .border_color(t.edge)
                        .px(px(10.0))
                        .py(px(10.0))
                        .typed(Type::Ui)
                        .text_color(t.ink_dim)
                        .child(text),
                )
                .into_any_element(),
            );
        }
        if let (Some(f), false) = (&folder, system_in_folder.is_empty()) {
            let cards: Vec<AnyElement> = system_in_folder
                .iter()
                .map(|a| self.card(a, &listing, &catalog, selected, cx))
                .collect();
            items.push(
                div()
                    .pt(px(16.0))
                    .child(nav_group_label(format!("System agents in {f}"), None, cx))
                    .child(div().flex().flex_col().gap(px(2.0)).children(cards))
                    .into_any_element(),
            );
        }
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(list_header(header, new_folder, cx))
            .child(
                div()
                    .flex_none()
                    .border_b_1()
                    .border_color(t.edge)
                    .p(px(12.0))
                    .child(tracked(
                        "agent-search",
                        div().relative().w_full().child(Input::new(&self.search)),
                    )),
            )
            .child(
                div()
                    .id("agent-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(8.0))
                    .pb(px(12.0))
                    .pt(px(8.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .children(items),
            )
            .into_any_element()
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
    }

    /// The open context menu: a row's, a folder's, or the editor's More actions.
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.clone()?;
        let library = self.library(cx);
        let mut items: Vec<AnyElement> = Vec::new();
        let at = match &menu {
            Menu::Agent { path, at } => {
                let agent = self.agent_at(path, cx)?;
                let item = |key: &str, label: &str, danger: bool, cx: &App| {
                    menu_item(
                        format!("agent-menu:{key}"),
                        label.to_string(),
                        danger,
                        false,
                        None,
                        cx,
                    )
                };
                let a = agent.clone();
                items.push(
                    item("open", "Open", false, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.menu = None;
                            this.open_agent(a.path.clone(), cx)
                        }))
                        .into_any_element(),
                );
                let a = agent.clone();
                items.push(
                    item("duplicate", "Duplicate", false, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_menu(cx);
                            this.duplicate(a.clone(), cx)
                        }))
                        .into_any_element(),
                );
                let p = agent.path.clone();
                items.push(
                    item("default", "Set as default", false, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_menu(cx);
                            this.set_default(p.clone(), cx)
                        }))
                        .into_any_element(),
                );
                if !is_managed(&agent) {
                    let a = agent.clone();
                    items.push(
                        item("move", "Move to folder…", false, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_menu(cx);
                                this.move_dialog(a.clone(), window, cx)
                            }))
                            .into_any_element(),
                    );
                }
                let a = agent.clone();
                items.push(
                    item("export", "Export .agent.json", false, cx)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_menu(cx);
                            this.export(a.clone(), cx)
                        }))
                        .into_any_element(),
                );
                if !is_managed(&agent) {
                    let label = if agent.modified {
                        "Restore shipped version"
                    } else {
                        "Delete agent"
                    };
                    let a = agent.clone();
                    items.push(
                        item("delete", label, true, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.close_menu(cx);
                                this.delete_dialog(a.clone(), window, cx)
                            }))
                            .into_any_element(),
                    );
                }
                *at
            }
            Menu::Folder { folder, at } => {
                let f = folder.clone();
                items.push(
                    menu_item(
                        "folder-menu:new",
                        format!("New agent in “{folder}”"),
                        false,
                        false,
                        None,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_menu(cx);
                        this.create_agent(Some(f.clone()), cx)
                    }))
                    .into_any_element(),
                );
                if library.folders.contains(folder) {
                    let groups = Folders::Yours {
                        group_uncategorized: library.group_uncategorized,
                    };
                    let occupied = self
                        .agents(cx)
                        .iter()
                        .any(|a| groups.of(a, &library) == *folder);
                    let f = folder.clone();
                    let item = menu_item(
                        "folder-menu:delete",
                        "Delete folder",
                        true,
                        occupied,
                        occupied.then_some("Move its agents out first."),
                        cx,
                    );
                    items.push(
                        item.when(!occupied, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.close_menu(cx);
                                this.delete_folder(f.clone(), cx)
                            }))
                        })
                        .into_any_element(),
                    );
                }
                *at
            }
            Menu::Editor { at } => {
                let (now, _) = self.working(&library, cx)?;
                if is_system(&now.agent) {
                    let a = now.agent.clone();
                    items.push(
                        menu_item(
                            "agent-editor-menu:reset",
                            "Reset to default",
                            false,
                            false,
                            None,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_menu(cx);
                            this.reset(a.clone(), cx)
                        }))
                        .into_any_element(),
                    );
                } else {
                    let draft = now.overlay.status == "draft";
                    items.push(
                        menu_item(
                            "agent-editor-menu:status",
                            if draft { "Publish" } else { "Unpublish" },
                            false,
                            false,
                            (!draft).then_some("Sessions can't spawn a draft agent by name."),
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_menu(cx);
                            this.patch(cx, |w| {
                                w.overlay.status = if draft { "published" } else { "draft" }.into()
                            })
                        }))
                        .into_any_element(),
                    );
                }
                *at
            }
        };
        let library_view = cx.entity();
        Some(context_menu(
            "agent-context-menu",
            at,
            items,
            move |_, cx| library_view.update(cx, |this, cx| this.close_menu(cx)),
            window,
            cx,
        ))
    }

    fn new_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. Review"));
        let library = cx.entity();
        let first = std::rc::Rc::new(std::cell::Cell::new(true));
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let name = input.read(cx).value().trim().to_string();
            let taken = {
                let view = library.read(cx);
                let all = view.agents(cx).to_vec();
                view.listing(&all, cx).folders.contains(&name)
            };
            let ready = !name.is_empty() && !taken;
            let create = {
                let (library, name) = (library.clone(), name.clone());
                move |_: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
                    w.close_dialog(cx);
                    library.update(cx, |this, cx| this.create_folder(name.clone(), cx));
                }
            };
            sized(dialog, Size::Md)
                .title("New folder")
                .child(tracked(
                    "agent-folder-name",
                    div().relative().child(Input::new(&input)),
                ))
                .footer(dialog_footer(
                    button("agent-folder-create", "Create folder", Variant::Primary, cx).map(|b| {
                        if ready {
                            b.on_click(create)
                        } else {
                            b.opacity(0.5)
                        }
                    }),
                    "agent-folder-create",
                    cx,
                ))
        });
    }

    fn move_dialog(&mut self, agent: AgentFile, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.agents(cx).to_vec();
        let folders = self.listing(&all, cx).folders;
        let combo =
            cx.new(|cx| FolderCombo::new("agent-move-target", "", folders, px(400.0), window, cx));
        let library = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let submit = {
                let (library, combo, agent) = (library.clone(), combo.clone(), agent.clone());
                move |_: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
                    let folder = combo.read(cx).value(cx);
                    w.close_dialog(cx);
                    library.update(cx, |this, cx| {
                        this.move_to_folder(agent.clone(), folder, cx)
                    });
                }
            };
            sized(dialog, Size::Md)
                .title("Move to folder")
                .child(combo.clone())
                .footer(dialog_footer(
                    button("agent-move-submit", "Move", Variant::Primary, cx).on_click(submit),
                    "agent-move-submit",
                    cx,
                ))
        });
    }

    /// The `ConfirmDialog` that deletes the file; Delete closes it and runs, as `archive` does.
    fn delete_dialog(&mut self, agent: AgentFile, window: &mut Window, cx: &mut Context<Self>) {
        let library = cx.entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let t = tokens(cx);
            let confirm = {
                let (library, agent) = (library.clone(), agent.clone());
                move |_: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
                    w.close_dialog(cx);
                    library.update(cx, |this, cx| this.remove(vec![agent.clone()], cx));
                }
            };
            sized(dialog, Size::Md)
                .title("Delete agent")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .child(
                            div()
                                .typed(Type::Body)
                                .text_color(t.ink_dim)
                                .child("This deletes the file from disk:"),
                        )
                        .child(
                            div()
                                .truncate()
                                .typed(Type::Meta)
                                .text_color(t.ink)
                                .child(agent.path.clone()),
                        )
                        .child(div().typed(Type::Ui).text_color(t.ink_dim).child(
                            "Sessions already running are unaffected; a modified system agent goes back to the version its plugin ships.",
                        )),
                )
                .footer(dialog_footer(
                    button("agent-delete-confirm", "Delete", Variant::Danger, cx).on_click(confirm),
                    "agent-delete-confirm",
                    cx,
                ))
        });
    }

    pub fn dump(&self, cx: &App) -> Value {
        let library = self.library(cx);
        let editor = self.working(&library, cx).map(|(now, base)| {
            json!({
                "path": now.agent.path,
                "name": now.agent.name,
                "description": now.agent.description,
                "model": now.agent.model,
                "memory": now.agent.memory,
                "tab": self.editor_tab.key(),
                "dirty": self.is_dirty(&now, &base, &library),
                "saving": self.saving,
                "readOnly": is_managed(&now.agent),
                "system": is_system(&now.agent),
                "default": self.is_default(&now.agent, &library),
                "status": now.overlay.status,
            })
        });
        json!({
            "kind": "agents",
            "tab": self.tab.key(),
            "project": self.scope.project,
            "selected": self.selected,
            "folder": self.folder,
            "search": self.search.read(cx).value().to_string(),
            "editor": editor,
            "menu": self.menu.as_ref().map(Menu::kind),
            "toast": self.toast.as_ref().map(|t| json!({
                "title": t.title,
                "message": t.message,
                "bad": t.bad,
                "shown": t.shown,
            })),
        })
    }
}

/// `ConfirmDialog`'s footer: Cancel, then the committing action.
fn dialog_footer(
    action: gpui::Stateful<gpui::Div>,
    id: &'static str,
    cx: &App,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .justify_end()
        .gap(px(8.0))
        .child(
            button("dialog-cancel", "Cancel", Variant::Subtle, cx)
                .on_click(|_, w, cx| w.close_dialog(cx)),
        )
        .child(tracked(id, action))
}

impl Render for AgentLibrary {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match self.tab {
            AgentTab::Yours => "Your agents",
            AgentTab::System => "System agents",
        };
        let id = format!("agent-library:{}", self.tab.key());
        if self.agents_loaded(cx).is_none() {
            let t = tokens(cx);
            return tracked(
                id,
                frame(
                    list_header(label, None, cx),
                    div()
                        .flex()
                        .justify_center()
                        .p(px(48.0))
                        .text_color(t.ink_dim)
                        .child(icon(Key::Loading, IconSize::Md)),
                    cx,
                )
                .relative(),
            );
        }
        let library = self.library(cx);
        let working = self.working(&library, cx);
        let selected = working.as_ref().map(|(now, _)| now.agent.path.clone());
        let list = self.render_list(selected.as_deref(), cx);
        let detail = match working {
            Some((now, base)) => self.render_editor(now, base, &library, window, cx),
            None => empty_state("Select an agent", cx).into_any_element(),
        };
        let menu = self.render_menu(window, cx);
        let toast = self.toast.clone().map(|toast| {
            let view = cx.entity();
            let lost = matches!(
                self.services.connection.read(cx).status(),
                crate::connection::Status::Lost { .. }
            );
            toast_card(
                &toast,
                lost,
                move |_, cx| {
                    view.update(cx, |this, cx| {
                        this.toast = None;
                        cx.notify();
                    })
                },
                cx,
            )
        });
        tracked(
            id,
            frame(list, detail, cx)
                .relative()
                .children(menu)
                .children(toast),
        )
    }
}

/// Keeps `FolderCombo`'s edits flowing into the draft; the editor builds it on first sight.
fn follow_combo(combo: &Entity<FolderCombo>, cx: &mut Context<AgentLibrary>) -> Subscription {
    cx.subscribe(combo, |this, _, e: &ComboEvent, cx| {
        let ComboEvent::Change(folder) = e;
        let folder = folder.clone();
        this.patch(cx, move |w| {
            if is_system(&w.agent) {
                w.overlay.folder = folder;
                return;
            }
            w.agent.category = Some(folder.trim().to_string()).filter(|f| !f.is_empty());
            w.overlay.folder.clear();
        });
    })
}
