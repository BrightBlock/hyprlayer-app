//! The agent library (`src/features/agents/`): the Workshop's Your agents and System agents.

mod editor;
pub(crate) mod model;
mod parts;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Point, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState, TextareaState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::agents::{
    AgentContextFile, AgentFile, AgentMcpServer, AgentOverlay, AgentStatus, overlay_key,
    remove_overlay_keys,
};
use hyprlayer_core::antigravity::AntigravityProbe;
use hyprlayer_core::claude::ClaudeProbe;
use hyprlayer_core::codex::CodexProbe;
use hyprlayer_core::settings::{AgentLibrarySettings, AppSettings};
use hyprlayer_models::Harness;
use hyprlayer_proto::WireError;
use hyprlayer_ui::badge::{Tone, badge};
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::icon::{Key, Size as IconSize, icon};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use hyprlayer_ui::type_scale::{PROSE, Type, Typed as _};
use serde_json::{Value, json};

use self::model::{
    AgentRow, Draft, EditorTab, Folders, ModelOption, NEW_AGENT_PATH, Working, agent_meta,
    agent_rows, claude_models, dirty, duplicate_agent, effective_harness, folder_list, is_complete,
    is_default_agent, is_draft, is_managed, new_agent, overlay_for_agent, protection_issue,
    removed_library, saved_library, short_description, stages_for_phase, system_folder_of,
    working_from_stored,
};
pub use self::model::{AgentTab, is_system, visible_agents};
use self::parts::{ComboEvent, FolderCombo, context_menu, folder_color};
use crate::error::UiError;
use crate::query::{Query, fetch};
use crate::services::Services;
use crate::workshop_state::{Scope, WorkshopRequest};
use hyprlayer_ui::button::Btn;
use hyprlayer_ui::card::empty_state;
use hyprlayer_ui::field::text_input;
use hyprlayer_ui::list_frame::ListCard as Card;
use hyprlayer_ui::list_frame::frame;
use hyprlayer_ui::list_frame::list_card_row;
use hyprlayer_ui::list_frame::list_header;
use hyprlayer_ui::list_frame::nav_filter_row;
use hyprlayer_ui::list_frame::nav_group_label;
use hyprlayer_ui::popover::menu_item;
use hyprlayer_ui::switch::toggle;

type ScopeRead<T> = Entity<Query<Option<String>, Vec<T>>>;

/// What the editor reads for the scope beside the agents themselves.
struct Reads {
    context: ScopeRead<AgentContextFile>,
    mcp: ScopeRead<AgentMcpServer>,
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
                project,
                &[],
                fetch(|c: Arc<RpcClient>, p: Option<String>| async move {
                    c.agent_mcp_servers(p).await
                }),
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

/// A row menu item: key, label, danger, shown, and what a click does with the row's agent.
type MenuAction = (
    &'static str,
    &'static str,
    bool,
    bool,
    fn(&mut AgentLibrary, AgentFile, &mut Window, &mut Context<AgentLibrary>),
);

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
    codex_probe: Entity<Query<(), CodexProbe>>,
    antigravity_probe: Entity<Query<(), AntigravityProbe>>,
    saving: bool,
    antigravity_seen: bool,
    helper_settings_seen: bool,
    protections_seen: bool,
    menu: Option<Menu>,
    fields: HashMap<Field, (FieldState, Subscription)>,
    folder_combo: Option<(Entity<FolderCombo>, Subscription)>,
    _agents: Subscription,
    _read_subscriptions: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkshopRequest> for AgentLibrary {}

pub static FAIL_AGENT_SETTINGS_SAVES: AtomicUsize = AtomicUsize::new(0);
pub static FAIL_AGENT_SETTINGS_DELAY_MS: AtomicU64 = AtomicU64::new(0);

fn take_fail_agent_settings_save() -> Option<u64> {
    let prev = FAIL_AGENT_SETTINGS_SAVES
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .ok()?;
    (prev > 0).then(|| FAIL_AGENT_SETTINGS_DELAY_MS.swap(0, Ordering::SeqCst))
}

fn no_agents_dir() -> WireError {
    WireError {
        code: "no_agents_dir".into(),
        message: "No .claude/agents directory for that scope.".into(),
        remedy: None,
        stale_transcript: None,
    }
}

fn agents_label(n: usize) -> &'static str {
    if n == 1 { "agent" } else { "agents" }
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
        let probe = services.claude_probe(cx);
        let codex_probe = services.codex_probe(cx);
        // server-compat: gated on antigravity_harness
        let antigravity_probe = services.antigravity_probe(cx);
        let antigravity_seen = services.connection.read(cx).antigravity_supported();
        let helper_settings_seen = services
            .connection
            .read(cx)
            .helper_agent_settings_supported();
        let protections_seen = services.connection.read(cx).agent_protections_supported();
        let subscriptions = vec![
            cx.observe(&services.settings, |_, _, cx| cx.notify()),
            cx.observe(&services.connection, |this, conn, cx| {
                let c = conn.read(cx);
                if c.client().is_some() {
                    this.antigravity_seen = c.antigravity_supported();
                    this.helper_settings_seen = c.helper_agent_settings_supported();
                    this.protections_seen = c.agent_protections_supported();
                }
                cx.notify();
            }),
            cx.observe(&probe, |_, _, cx| cx.notify()),
            cx.observe(&codex_probe, |_, _, cx| cx.notify()),
            cx.observe(&antigravity_probe, |_, _, cx| cx.notify()),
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
            codex_probe,
            antigravity_probe,
            saving: false,
            antigravity_seen,
            helper_settings_seen,
            protections_seen,
            menu: None,
            fields: HashMap::new(),
            folder_combo: None,
            _agents: agents,
            _read_subscriptions: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.observe_reads(cx);
        this
    }

    fn observe_reads(&mut self, cx: &mut Context<Self>) {
        self._read_subscriptions = vec![
            cx.observe(&self.reads.context, |_, _, cx| cx.notify()),
            cx.observe(&self.reads.mcp, |_, _, cx| cx.notify()),
            cx.observe(&self.scope.agent_skills, |_, _, cx| cx.notify()),
        ];
    }

    /// The scope changed: `onProject` clears the selected agent and its editor tab.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self._agents = cx.observe(&scope.agents, |_, _, cx| cx.notify());
        self.reads = Reads::new(&self.services, scope.project.clone(), cx);
        self.scope = scope;
        self.observe_reads(cx);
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

    pub(super) fn antigravity_supported(&self, cx: &App) -> bool {
        let conn = self.services.connection.read(cx);
        if conn.client().is_some() {
            conn.antigravity_supported()
        } else {
            self.antigravity_seen
        }
    }

    pub(super) fn helper_settings_supported(&self, cx: &App) -> bool {
        let conn = self.services.connection.read(cx);
        if conn.client().is_some() {
            conn.helper_agent_settings_supported()
        } else {
            self.helper_settings_seen
        }
    }

    pub(super) fn protections_supported(&self, cx: &App) -> bool {
        let conn = self.services.connection.read(cx);
        if conn.client().is_some() {
            conn.agent_protections_supported()
        } else {
            self.protections_seen
        }
    }

    pub(super) fn server_os<'a>(&self, cx: &'a App) -> &'a str {
        self.services.connection.read(cx).server_os()
    }

    pub(super) fn harness_model_choices(&self, harness: Harness, cx: &App) -> Vec<String> {
        let providers = self.services.app_settings(cx).map(|s| s.providers);
        let mut choices: Vec<String> = Vec::new();
        fn push_unique(choices: &mut Vec<String>, id: &str) {
            let trimmed = id.trim();
            if !trimmed.is_empty() && !choices.iter().any(|c| c == trimmed) {
                choices.push(trimmed.to_string());
            }
        }
        match harness {
            Harness::Claude => {}
            Harness::Codex => {
                if let Some(p) = providers.as_ref() {
                    if let Some(d) = &p.codex.default_model {
                        push_unique(&mut choices, d);
                    }
                    for m in &p.codex.selected_models {
                        push_unique(&mut choices, m);
                    }
                }
                if choices.is_empty()
                    && let Some(probe) = self.codex_probe.read(cx).last()
                {
                    for m in &probe.models {
                        push_unique(&mut choices, &m.id);
                    }
                }
            }
            Harness::Opencode => {
                if let Some(p) = providers.as_ref() {
                    if let Some(d) = &p.opencode.default_model {
                        push_unique(&mut choices, d);
                    }
                    for m in &p.opencode.selected_models {
                        push_unique(&mut choices, m);
                    }
                    for m in &p.ollama.selected_models {
                        push_unique(&mut choices, &format!("ollama/{m}"));
                    }
                }
            }
            Harness::Antigravity => {
                if let Some(p) = providers.as_ref() {
                    if let Some(d) = &p.antigravity.default_model {
                        push_unique(&mut choices, d);
                    }
                    for m in &p.antigravity.selected_models {
                        push_unique(&mut choices, m);
                    }
                }
                if choices.is_empty()
                    && let Some(probe) = self.antigravity_probe.read(cx).last()
                {
                    for m in &probe.models {
                        push_unique(&mut choices, &m.id);
                    }
                }
            }
        }
        choices
    }

    fn project_name(&self) -> Option<String> {
        self.scope
            .project
            .as_deref()
            .map(|p| crate::format::basename(p).to_string())
    }

    fn live_draft(&self) -> Option<&Draft> {
        let selected = self.selected.as_deref()?;
        self.draft
            .as_ref()
            .filter(|d| d.now.agent.path == selected || selected == NEW_AGENT_PATH)
    }

    /// The editor's agent as edited, and as it opened: the draft, else the stored file.
    fn working(&self, library: &AgentLibrarySettings, cx: &App) -> Option<(Working, Working)> {
        self.live_draft()
            .map(|draft| (draft.now.clone(), draft.base.clone()))
            .or_else(|| {
                let selected = self.selected.as_deref()?;
                let stored = self.agents(cx).iter().find(|a| a.path == selected)?;
                let overlay = overlay_for_agent(library, stored, self.scope.project.as_deref());
                let working = working_from_stored(stored, overlay);
                Some((working.clone(), working))
            })
    }

    fn is_default(&self, agent: &AgentFile, library: &AgentLibrarySettings) -> bool {
        self.default_intent
            .unwrap_or_else(|| is_default_agent(library, agent, self.scope.project.as_deref()))
    }

    fn is_dirty(&self, now: &Working, base: &Working, library: &AgentLibrarySettings) -> bool {
        let stored_default = is_default_agent(library, &base.agent, self.scope.project.as_deref());
        dirty(
            now,
            base,
            self.default_intent.is_some_and(|d| d != stored_default),
        )
    }

    /// `patchDraft`: the first edit starts a draft from what the editor shows.
    fn patch(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Working)) {
        let library = self.library(cx);
        let Some(mut draft) = self
            .working(&library, cx)
            .map(|(now, base)| Draft { base, now })
        else {
            return;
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
        let title = title.to_string();
        self.scope
            .toast
            .update(cx, |t, cx| t.show(title, message, bad, cx));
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
        let blank = AgentFile {
            category,
            ..new_agent(self.new_source())
        };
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

    fn save(&mut self, cx: &mut Context<Self>) {
        let library = self.library(cx);
        let Some((now, base)) = self.working(&library, cx) else {
            return;
        };
        if self.saving
            || is_managed(&now.agent)
            || now.agent.parse_error.is_some()
            || !is_complete(&now.agent)
            || !self.is_dirty(&now, &base, &library)
        {
            return;
        }
        let is_default = self.is_default(&now.agent, &library);
        let stored_default = is_default_agent(&library, &base.agent, self.scope.project.as_deref());
        let stored_file = self
            .agents(cx)
            .iter()
            .find(|a| a.path == base.agent.path)
            .cloned();
        let stored_overlay =
            overlay_for_agent(&library, &base.agent, self.scope.project.as_deref());
        let project = self.scope.project.clone();
        let is_new = base.agent.path.is_empty();
        let first_plugin_edit = is_system(&base.agent) && !base.agent.modified;
        let scope_changed =
            !is_new && !is_system(&base.agent) && base.agent.source != now.agent.source;
        let needs_new_path = is_new || first_plugin_edit || scope_changed;
        let file_changed = needs_new_path
            || now.agent != base.agent
            || stored_file.as_ref().is_some_and(|raw| {
                raw.effort != now.agent.effort || raw.permission_mode != now.agent.permission_mode
            });
        let mut cleaned_overlay = now.overlay.clone();
        cleaned_overlay.effort = None;
        cleaned_overlay.permission_mode = None;
        let library_changed = needs_new_path
            || cleaned_overlay != stored_overlay
            || is_default != stored_default
            || stored_overlay.effort.is_some()
            || stored_overlay.permission_mode.is_some();

        self.saving = true;
        cx.notify();
        let next = now.clone();
        let original_base = base.clone();
        crate::settings_store::write(
            &self.services.settings.clone(),
            move |c| async move {
                let agent = next.agent;
                let saved = if file_changed {
                    let path = if needs_new_path {
                        let source = if agent.source == "project" {
                            "project"
                        } else {
                            "user"
                        };
                        c.new_agent_file_path(agent.name.clone(), source.into(), project.clone())
                            .await?
                            .ok_or_else(no_agents_dir)?
                    } else {
                        agent.path.clone()
                    };
                    let mut to_save = AgentFile {
                        path: path.clone(),
                        ..agent.clone()
                    };
                    if needs_new_path {
                        to_save.fingerprint = None;
                        to_save.updated_at = None;
                    }
                    c.save_agent_file(to_save).await?
                } else {
                    agent.clone()
                };
                if library_changed {
                    let mut settings = match c.get_app_settings().await {
                        Ok(s) => s,
                        Err(err) => {
                            if file_changed
                                && let Some(partial) = rollback_agent_file(
                                    &c,
                                    needs_new_path,
                                    &saved,
                                    &original_base.agent,
                                    stored_file.as_ref(),
                                    project.clone(),
                                )
                                .await
                            {
                                return Err(partial);
                            }
                            return Err(err);
                        }
                    };
                    saved_library(
                        &mut settings.agents,
                        &original_base.agent,
                        &saved,
                        project.as_deref(),
                        cleaned_overlay,
                        is_default,
                    );
                    let settings_result = if let Some(delay_ms) = take_fail_agent_settings_save() {
                        if delay_ms > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        }
                        Err(WireError {
                            code: "settings_save_failed".into(),
                            message: "Settings could not be saved.".into(),
                            remedy: None,
                            stale_transcript: None,
                        })
                    } else {
                        c.set_app_settings(settings).await
                    };
                    if let Err(err) = settings_result {
                        if file_changed
                            && let Some(partial) = rollback_agent_file(
                                &c,
                                needs_new_path,
                                &saved,
                                &original_base.agent,
                                stored_file.as_ref(),
                                project.clone(),
                            )
                            .await
                        {
                            return Err(partial);
                        }
                        return Err(err);
                    }
                }
                if scope_changed
                    && !original_base.agent.path.is_empty()
                    && original_base.agent.path != saved.path
                {
                    c.delete_agent_file(original_base.agent.path.clone())
                        .await?;
                }
                Ok(saved)
            },
            move |this, result, cx| {
                this.saving = false;
                match result {
                    Ok(saved) => {
                        this.draft = None;
                        this.default_intent = None;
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

    fn remove(&mut self, batch: Vec<AgentFile>, cx: &mut Context<Self>) {
        let paths: Vec<String> = batch.iter().map(|a| a.path.clone()).collect();
        let project = self.scope.project.clone();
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
                    let removed = batch.clone();
                    let project = project.clone();
                    this.write_library(cx, move |library| {
                        removed_library(library, &removed, project.as_deref())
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
        let orig_overlay = overlay_for_agent(&self.library(cx), &agent, project.as_deref());
        let mut copy_overlay = orig_overlay.clone();
        copy_overlay.effort = None;
        copy_overlay.permission_mode = None;
        crate::settings_store::write(
            &self.services.settings.clone(),
            move |c| async move {
                let copy = duplicate_agent(&agent, &orig_overlay);
                let path = c
                    .new_agent_file_path(copy.name.clone(), copy.source.clone(), project.clone())
                    .await?
                    .ok_or_else(no_agents_dir)?;
                let saved = c.save_agent_file(AgentFile { path, ..copy }).await?;
                if !copy_overlay.is_empty() {
                    let mut settings = match c.get_app_settings().await {
                        Ok(s) => s,
                        Err(err) => {
                            let _ = c.delete_agent_file(saved.path.clone()).await;
                            return Err(err);
                        }
                    };
                    let key = overlay_key(&saved, project.as_deref().map(Path::new));
                    if !key.is_empty() {
                        settings.agents.overlays.insert(key, copy_overlay);
                    }
                    if let Err(err) = c.set_app_settings(settings).await {
                        let _ = c.delete_agent_file(saved.path.clone()).await;
                        return Err(err);
                    }
                }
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

    fn move_to_folder(&mut self, agent: AgentFile, folder: String, cx: &mut Context<Self>) {
        let trimmed = folder.trim().to_string();
        let label = if trimmed.is_empty() {
            "no folder".to_string()
        } else {
            trimmed.clone()
        };
        let project = self.scope.project.clone();
        if is_system(&agent) {
            let moved = agent.clone();
            let folder_value = (!trimmed.is_empty()).then_some(trimmed);
            self.write_library(cx, move |library| {
                let root = project.as_deref().map(Path::new);
                let mut overlay = overlay_for_agent(library, &moved, project.as_deref());
                overlay.folder = folder_value.clone();
                remove_overlay_keys(&mut library.overlays, &moved, root);
                if !overlay.is_empty() {
                    let key = overlay_key(&moved, root);
                    if !key.is_empty() {
                        library.overlays.insert(key, overlay);
                    }
                }
            });
            self.refetch(cx);
            self.flash(format!("Moved to {label}"), cx);
            return;
        }
        let category = (!trimmed.is_empty()).then_some(trimmed);
        let moved = agent.clone();
        self.services.call(
            move |c| async move { c.save_agent_file(AgentFile { category, ..agent }).await },
            move |this, result, cx| {
                match result {
                    Ok(_) => {
                        let moved = moved.clone();
                        let project = project.clone();
                        this.write_library(cx, move |library| {
                            let root = project.as_deref().map(Path::new);
                            let mut overlay =
                                overlay_for_agent(library, &moved, project.as_deref());
                            if overlay.folder.take().is_some() {
                                remove_overlay_keys(&mut library.overlays, &moved, root);
                                if !overlay.is_empty() {
                                    let key = overlay_key(&moved, root);
                                    if !key.is_empty() {
                                        library.overlays.insert(key, overlay);
                                    }
                                }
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
        let overlay = overlay_for_agent(&self.library(cx), &agent, self.scope.project.as_deref());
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

    fn set_default(&mut self, agent: &AgentFile, cx: &mut Context<Self>) {
        let key = overlay_key(agent, self.scope.project.as_deref().map(Path::new));
        self.write_library(cx, move |library| {
            library.default_agent = (!key.is_empty()).then(|| key.clone());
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
        let folders = folder_list(&in_scope, &library, self.scope.project.as_deref(), resolver);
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
            Btn::new("agent-new", "New agent")
                .primary()
                .render(
                    cx.listener(move |this, _, _, cx| this.create_agent(folder.clone(), cx)),
                    cx,
                )
                .w_full()
                .justify_center()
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
        let filed: Vec<String> = listing
            .in_scope
            .iter()
            .map(|a| {
                listing
                    .resolver
                    .of(a, &listing.library, self.scope.project.as_deref())
            })
            .filter(|f| !f.is_empty())
            .collect();
        let total = listing.in_scope.len();
        let group = listing.library.group_uncategorized;
        let all_row = tracked(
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
        .into_any_element();
        let folder_rows = listing.folders.iter().map(|f| {
            let id = format!("agent-filter:{f}");
            let (pick, menu) = (f.clone(), f.clone());
            tracked(
                id.clone(),
                nav_filter_row(
                    SharedString::from(id),
                    f.clone(),
                    Some(filed.iter().filter(|g| *g == f).count()),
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
            .into_any_element()
        });
        let rows: Vec<AnyElement> = std::iter::once(all_row).chain(folder_rows).collect();
        let t = tokens(cx);
        Some(
            div()
                .child(nav_group_label("Folders", None, cx))
                .child(div().flex().flex_col().gap(zpx(2.0)).children(rows))
                .when(self.tab == AgentTab::Yours, |el| {
                    el.child(
                        div()
                            .mt(zpx(8.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(zpx(12.0))
                            .px(zpx(10.0))
                            .py(zpx(6.0))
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
        let project = self.scope.project.as_deref();
        let overlay = overlay_for_agent(&listing.library, agent, project);
        if agent.parse_error.is_some() {
            tokens(cx).bad
        } else if is_draft(agent, &overlay) {
            tokens(cx).warn
        } else {
            let resolver = if is_system(agent) {
                Folders::System
            } else {
                listing.resolver
            };
            folder_color(&resolver.of(agent, &listing.library, project), cx)
        }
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
        let project = self.scope.project.as_deref();
        let overlay = overlay_for_agent(library, agent, project);
        let system = is_system(agent);
        let meta = agent_meta(agent, &overlay, catalog);
        let badges: Vec<_> = [
            (
                is_default_agent(library, agent, project),
                "Default",
                Tone::Accent,
            ),
            (agent.parse_error.is_some(), "Error", Tone::Bad),
            (is_draft(agent, &overlay), "Draft", Tone::Warn),
            (
                self.helper_settings_supported(cx)
                    && protection_issue(
                        agent,
                        &overlay,
                        self.server_os(cx),
                        self.protections_supported(cx),
                    )
                    .is_some(),
                "Blocked",
                Tone::Warn,
            ),
            (system && self.tab != AgentTab::System, "System", Tone::Dim),
            (is_managed(agent), "Read-only", Tone::Dim),
        ]
        .into_iter()
        .filter(|(on, ..)| *on)
        .map(|(_, label, tone)| badge(label, tone, cx))
        .collect();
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
                            .gap(zpx(4.0))
                            .children(badges)
                            .into_any_element()
                    }),
                    description: (!agent.description.is_empty())
                        .then(|| short_description(&agent.description).into()),
                    meta: Some(meta.into_any_element()),
                    leading: Some(
                        div()
                            .size(zpx(6.0))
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
                .gap(zpx(8.0))
                .rounded(zpx(6.0))
                .px(zpx(10.0))
                .py(zpx(8.0))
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
        let project = self.scope.project.as_deref();
        let flat: Vec<&AgentFile> = match &folder {
            Some(f) => listing
                .visible
                .iter()
                .copied()
                .filter(|a| listing.resolver.of(a, &listing.library, project) == *f)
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
            |a| listing.resolver.of(a, &listing.library, project),
            &keep_empty,
        );
        let system_in_folder: Vec<&AgentFile> = match (&folder, self.tab) {
            (Some(f), AgentTab::Yours) => {
                visible_agents(&all, AgentTab::System, project_scope, &search)
                    .into_iter()
                    .filter(|a| system_folder_of(a, &listing.library, project) == *f)
                    .collect()
            }
            _ => Vec::new(),
        };
        let (total, empty) = if folder.is_some() {
            (flat.len(), flat.is_empty())
        } else {
            (listing.visible.len(), rows.is_empty())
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
                    .size(zpx(24.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(4.0))
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder_dialog(window, cx)))
                    .child(icon(Key::Folder, IconSize::Sm)),
            )
            .into_any_element()
        });
        let listed: Vec<AnyElement> = if folder.is_some() {
            flat.iter()
                .map(|agent| self.card(agent, &listing, &catalog, selected, cx))
                .collect()
        } else {
            rows.iter()
                .map(|row| match row {
                    AgentRow::Group {
                        folder,
                        count,
                        open,
                    } => self.folder_row(folder, *count, *open, cx),
                    AgentRow::Agent { agent, indented } => {
                        let card = self.card(agent, &listing, &catalog, selected, cx);
                        // Centres the child's dot under the folder icon: 10 + 7 - (1 + 10 + 3).
                        div()
                            .when(*indented, |el| el.pl(zpx(3.0)))
                            .child(card)
                            .into_any_element()
                    }
                })
                .collect()
        };
        let empty_note = (empty && !loading).then(|| {
            let text = if !search.is_empty() {
                format!("No agents match “{search}”")
            } else if self.tab == AgentTab::System {
                "No system agents".into()
            } else {
                "No agents yet".into()
            };
            tracked(
                "agent-list-empty",
                div()
                    .relative()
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
                    .child(text),
            )
            .into_any_element()
        });
        let system_section = folder
            .as_ref()
            .filter(|_| !system_in_folder.is_empty())
            .map(|f| {
                let cards: Vec<AnyElement> = system_in_folder
                    .iter()
                    .map(|a| self.card(a, &listing, &catalog, selected, cx))
                    .collect();
                div()
                    .pt(zpx(16.0))
                    .child(nav_group_label(format!("System agents in {f}"), None, cx))
                    .child(div().flex().flex_col().gap(zpx(2.0)).children(cards))
                    .into_any_element()
            });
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
                    .p(zpx(12.0))
                    .child(tracked(
                        "agent-search",
                        div()
                            .relative()
                            .w_full()
                            .child(text_input(&self.search, cx)),
                    )),
            )
            .child(
                div()
                    .id("agent-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(zpx(8.0))
                    .pb(zpx(12.0))
                    .pt(zpx(8.0))
                    .flex()
                    .flex_col()
                    .gap(zpx(2.0))
                    .children(listed)
                    .children(empty_note)
                    .children(system_section),
            )
            .into_any_element()
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        cx.notify();
    }

    /// Escape closes the open menu; false when none was open.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.menu.is_some();
        self.close_menu(cx);
        open
    }

    /// The open context menu: a row's, a folder's, or the editor's More actions.
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (items, at) = match self.menu.clone()? {
            Menu::Agent { path, at } => (self.agent_menu(&self.agent_at(&path, cx)?, cx), at),
            Menu::Folder { folder, at } => (self.folder_menu(&folder, cx), at),
            Menu::Editor { at } => (self.editor_menu(cx)?, at),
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

    /// A row's menu; a managed agent has no Move or Delete.
    fn agent_menu(&self, agent: &AgentFile, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let editable = !is_managed(agent);
        let can_start_chat = self.services.connection.read(cx).chat_agent_supported()
            && !is_managed(agent)
            && !agent.name.trim().is_empty();
        let delete = if agent.modified {
            "Restore shipped version"
        } else {
            "Delete agent"
        };
        let actions: [MenuAction; 7] = [
            ("open", "Open", false, true, |this, a, _, cx| {
                this.menu = None;
                this.open_agent(a.path, cx)
            }),
            (
                "start-chat",
                "Start a chat",
                false,
                can_start_chat,
                |this, a, _, cx| {
                    this.close_menu(cx);
                    let project = this.scope.project.clone();
                    let key = overlay_key(&a, project.as_deref().map(Path::new));
                    let target_project = (a.source == "project").then_some(project).flatten();
                    cx.emit(WorkshopRequest::StartChat {
                        key,
                        name: a.name,
                        project: target_project,
                    });
                },
            ),
            ("duplicate", "Duplicate", false, true, |this, a, _, cx| {
                this.close_menu(cx);
                this.duplicate(a, cx)
            }),
            (
                "default",
                "Set as default",
                false,
                true,
                |this, a, _, cx| {
                    this.close_menu(cx);
                    this.set_default(&a, cx)
                },
            ),
            (
                "move",
                "Move to folder…",
                false,
                editable,
                |this, a, window, cx| {
                    this.close_menu(cx);
                    this.move_dialog(a, window, cx)
                },
            ),
            (
                "export",
                "Export .agent.json",
                false,
                true,
                |this, a, _, cx| {
                    this.close_menu(cx);
                    this.export(a, cx)
                },
            ),
            ("delete", delete, true, editable, |this, a, window, cx| {
                this.close_menu(cx);
                this.delete_dialog(a, window, cx)
            }),
        ];
        actions
            .into_iter()
            .filter(|(.., shown, _)| *shown)
            .map(|(key, label, danger, _, run)| {
                let agent = agent.clone();
                menu_item(
                    format!("agent-menu:{key}"),
                    label.to_string(),
                    danger,
                    false,
                    None,
                    cx,
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| run(this, agent.clone(), window, cx)),
                )
                .into_any_element()
            })
            .collect()
    }

    /// A folder's menu; only a named folder can be deleted, and only once it is empty.
    fn folder_menu(&self, folder: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let library = self.library(cx);
        let f = folder.to_string();
        let new = menu_item(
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
        .into_any_element();
        let delete = library.folders.iter().any(|f| f == folder).then(|| {
            let groups = Folders::Yours {
                group_uncategorized: library.group_uncategorized,
            };
            let occupied = self
                .agents(cx)
                .iter()
                .any(|a| groups.of(a, &library, self.scope.project.as_deref()) == folder);
            let f = folder.to_string();
            menu_item(
                "folder-menu:delete",
                "Delete folder",
                true,
                occupied,
                occupied.then_some("Move its agents out first."),
                cx,
            )
            .when(!occupied, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| {
                    this.close_menu(cx);
                    this.delete_folder(f.clone(), cx)
                }))
            })
            .into_any_element()
        });
        std::iter::once(new).chain(delete).collect()
    }

    /// The editor's More actions: Reset for a system agent, else Publish or Unpublish.
    fn editor_menu(&self, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let library = self.library(cx);
        let (now, _) = self.working(&library, cx)?;
        let item = if is_system(&now.agent) {
            let a = now.agent.clone();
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
        } else {
            let draft = now.overlay.status == Some(AgentStatus::Draft);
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
                    w.overlay.status = if draft {
                        None
                    } else {
                        Some(AgentStatus::Draft)
                    };
                })
            }))
        };
        Some(vec![item.into_any_element()])
    }

    fn new_folder_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. Review"));
        let library = cx.entity();
        let first = std::rc::Rc::new(std::cell::Cell::new(true));
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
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
            sized(dialog, Size::Md, window)
                .close_button(false)
                .title(hyprlayer_ui::dialog::title("New folder"))
                .child(tracked(
                    "agent-folder-name",
                    div().relative().child(text_input(&input, cx)),
                ))
                .footer(dialog_footer(
                    Btn::new("agent-folder-create", "Create folder")
                        .primary()
                        .disabled(!ready)
                        .render(create, cx),
                    cx,
                ))
        });
    }

    fn move_dialog(&mut self, agent: AgentFile, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.agents(cx).to_vec();
        let folders = self.listing(&all, cx).folders;
        let combo = cx.new(|cx| move_target(folders, window, cx));
        let library = cx.entity();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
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
            sized(dialog, Size::Md, window)
                .close_button(false)
                .title(hyprlayer_ui::dialog::title("Move to folder"))
                .child(combo.clone())
                .footer(dialog_footer(
                    Btn::new("agent-move-submit", "Move")
                        .primary()
                        .render(submit, cx),
                    cx,
                ))
        });
    }

    /// The `ConfirmDialog` that deletes the file; Delete closes it and runs, as `archive` does.
    fn delete_dialog(&mut self, agent: AgentFile, window: &mut Window, cx: &mut Context<Self>) {
        let library = cx.entity();
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let confirm = {
                let (library, agent) = (library.clone(), agent.clone());
                move |_: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
                    w.close_dialog(cx);
                    library.update(cx, |this, cx| this.remove(vec![agent.clone()], cx));
                }
            };
            sized(dialog, Size::Md, window).close_button(false)
                .title(hyprlayer_ui::dialog::title("Delete agent"))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(zpx(12.0))
                        .child(
                            div()
                                .typed(Type::Body)
                                .line_height(Type::Body.leading(PROSE))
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
                    Btn::new("agent-delete-confirm", "Delete")
                        .danger()
                        .render(confirm, cx),
                    cx,
                ))
        });
    }

    pub fn dump(&self, cx: &App) -> Value {
        let library = self.library(cx);
        let editor = self.working(&library, cx).map(|(now, base)| {
            let harness = effective_harness(&now.overlay);
            let effective_model = match harness {
                Harness::Claude => now.agent.model.clone(),
                other => now.overlay.harness_model(other).map(str::to_string),
            };
            json!({
                "path": now.agent.path,
                "name": now.agent.name,
                "description": now.agent.description,
                "model": now.agent.model,
                "effectiveModel": effective_model,
                "effort": now.agent.effort,
                "permissionMode": now.agent.permission_mode,
                "harness": now.overlay.harness,
                "memory": now.agent.memory,
                "tools": now.agent.tools,
                "toolsExplicit": now.agent.tools_explicit,
                "network": now.overlay.network,
                "outsideWorktree": now.overlay.outside_worktree,
                "parseError": now.agent.parse_error,
                "fieldWarnings": now.agent.field_warnings,
                "tab": self.editor_tab.key(),
                "dirty": self.is_dirty(&now, &base, &library),
                "saving": self.saving,
                "readOnly": is_managed(&now.agent) || now.agent.parse_error.is_some(),
                "system": is_system(&now.agent),
                "default": self.is_default(&now.agent, &library),
                "status": now.overlay.status.unwrap_or(AgentStatus::Published).as_str(),
                "helperBlocked": self.helper_settings_supported(cx)
                    && protection_issue(
                        &now.agent,
                        &now.overlay,
                        self.server_os(cx),
                        self.protections_supported(cx),
                    )
                    .is_some(),
                "antigravitySupported": self.antigravity_supported(cx),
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
        })
    }
}

/// `ConfirmDialog`'s footer: Cancel, then the committing action.
fn dialog_footer(action: hyprlayer_ui::button::ButtonFrame, cx: &App) -> impl IntoElement {
    hyprlayer_ui::dialog::footer(
        Btn::new("dialog-cancel", "Cancel").render(|_, w, cx| w.close_dialog(cx), cx),
        action,
    )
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
                        .p(zpx(48.0))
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
        tracked(id, frame(list, detail, cx).relative().children(menu))
    }
}

/// "Move to folder"'s field: its list sits in a dialog, so it paints on the menu layer, over it.
fn move_target(
    folders: Vec<String>,
    window: &mut Window,
    cx: &mut Context<FolderCombo>,
) -> FolderCombo {
    FolderCombo::new(
        "agent-move-target",
        "",
        folders,
        zpx(400.0),
        hyprlayer_ui::popover::Layer::Menu,
        window,
        cx,
    )
}

/// Keeps `FolderCombo`'s edits flowing into the draft; the editor builds it on first sight.
fn follow_combo(combo: &Entity<FolderCombo>, cx: &mut Context<AgentLibrary>) -> Subscription {
    cx.subscribe(combo, |this, _, e: &ComboEvent, cx| {
        let ComboEvent::Change(folder) = e;
        let trimmed = folder.trim().to_string();
        let next = (!trimmed.is_empty()).then_some(trimmed);
        this.patch(cx, move |w| {
            if is_system(&w.agent) {
                w.overlay.folder = next;
            } else {
                w.agent.category = next;
                w.overlay.folder = None;
            }
        });
    })
}

fn rollback_skipped_error() -> WireError {
    WireError {
        code: "agent_rollback_skipped".into(),
        message: "The agent file was saved, but settings could not be saved. The file has changed on disk since, so it was left untouched.".into(),
        remedy: None,
        stale_transcript: None,
    }
}

async fn rollback_agent_file(
    client: &RpcClient,
    created_new: bool,
    saved: &AgentFile,
    base: &AgentFile,
    raw_stored: Option<&AgentFile>,
    project: Option<String>,
) -> Option<WireError> {
    let Some(expected_fp) = saved.fingerprint.clone() else {
        return Some(rollback_skipped_error());
    };
    if created_new {
        let still_same = client
            .list_agent_files(project)
            .await
            .ok()
            .and_then(|files| files.into_iter().find(|a| a.path == saved.path))
            .is_some_and(|cur| cur.fingerprint.as_deref() == Some(expected_fp.as_str()));
        if !still_same {
            return Some(rollback_skipped_error());
        }
        return client
            .delete_agent_file(saved.path.clone())
            .await
            .err()
            .map(|_| rollback_skipped_error());
    }
    let restore = raw_stored.unwrap_or(base).clone();
    client
        .save_agent_file(AgentFile {
            fingerprint: Some(expected_fp),
            updated_at: None,
            ..restore
        })
        .await
        .err()
        .map(|_| rollback_skipped_error())
}
