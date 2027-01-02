//! `ProjectSettingsDialog`: one project's scripts, Lead Engineer, worktree files, branch types and
//! backend health. Each card is its own read and its own save, as the webview's queries are.

mod icon;
mod script;
mod view;

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, ParentElement as _, ScrollHandle,
    Styled as _, Subscription, Task, WeakEntity, Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use hyprlayer_client::client::RpcClient;
use hyprlayer_client::error::AppError;
use hyprlayer_core::CoreError;
use hyprlayer_core::branch_prefix::{BranchPrefix, PrefixSource};
use hyprlayer_core::pr::MergeMethod;
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::runtime::projects::{BackendHealth, ProjectInspection};
use hyprlayer_core::settings::LeadRuleScope;
use hyprlayer_models::{Harness, LeadView};
use hyprlayer_proto::WireError;
use hyprlayer_server::rpc::ResolvedBranchPrefixes;
use hyprlayer_ui::dialog::{Size, sized};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use serde_json::{Value, json};

use crate::connection::Connection;
use crate::error::UiError;
use crate::features::settings::branch_types::{BranchTypes, Commit, Look, Scope};
use crate::io::Io;
use crate::navigation::Navigation;
use crate::query::Query;
use crate::state::merge_line::{rpc_get_method, rpc_set_method};

const AUTOSAVE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScriptSlot {
    Setup,
    Run,
    Archive,
    Check,
}

impl ScriptSlot {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Run => "run",
            Self::Archive => "archive",
            Self::Check => "check",
        }
    }
}

const BASE_SLOTS: [ScriptSlot; 3] = [ScriptSlot::Setup, ScriptSlot::Run, ScriptSlot::Archive];
const MERGE_SLOTS: [ScriptSlot; 4] = [
    ScriptSlot::Setup,
    ScriptSlot::Run,
    ScriptSlot::Archive,
    ScriptSlot::Check,
];

/// A card's read.
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(UiError),
}

impl<T> Load<T> {
    fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            _ => None,
        }
    }

    fn error(&self) -> Option<&UiError> {
        match self {
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }

    fn state(&self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready(_) => "ready",
            Self::Failed(_) => "failed",
        }
    }
}

impl<T> From<Result<T, UiError>> for Load<T> {
    fn from(result: Result<T, UiError>) -> Self {
        result.map_or_else(Self::Failed, Self::Ready)
    }
}

/// A card's write, as a react-query mutation reports it.
#[derive(Default)]
pub enum Save {
    #[default]
    Idle,
    Pending,
    Failed(UiError),
}

impl Save {
    fn pending(&self) -> bool {
        matches!(self, Self::Pending)
    }

    fn error(&self) -> Option<&UiError> {
        match self {
            Self::Failed(error) => Some(error),
            _ => None,
        }
    }
}

struct Files {
    list: Load<Vec<String>>,
    save: Save,
    input: Entity<InputState>,
    scroll: ScrollHandle,
}

struct Types {
    read: Load<ResolvedBranchPrefixes>,
    save: Save,
    editor: Entity<BranchTypes>,
}

struct Scripts {
    saved: Load<ScriptSettings>,
    /// Seeded once from the first read; edits land here and save after `AUTOSAVE`.
    draft: Option<ScriptSettings>,
    editors: Vec<(ScriptSlot, Entity<TextareaState>)>,
    save: Save,
    saved_once: bool,
    /// Saves sent; only the newest one's outcome sets `save`.
    sent: u64,
    check_in_flight: u32,
    /// The draft the armed timer will send; a close sends it at once.
    pending: Option<ScriptSettings>,
    timer: Option<Task<()>>,
}

struct MergeCard {
    read: Load<MergeMethod>,
    save: Save,
}

impl Scripts {
    fn dirty(&self) -> bool {
        matches!((&self.draft, self.saved.ready()), (Some(d), Some(s)) if script_differs(d, s))
    }

    fn should_send_check(&self, next: &ScriptSettings) -> bool {
        self.check_in_flight > 0
            || self.saved.ready().is_some_and(|saved| {
                script(next, ScriptSlot::Check) != script(saved, ScriptSlot::Check)
            })
    }

    fn wire_payload(&self, next: &ScriptSettings) -> (ScriptSettings, bool) {
        let send_check = self.should_send_check(next);
        let mut sent = next.clone();
        if !send_check {
            sent.check = None;
        }
        (sent, send_check)
    }

    fn status(&self) -> Option<&'static str> {
        // A refused save shows its note instead.
        self.draft
            .as_ref()
            .filter(|_| self.save.error().is_none())?;
        if self.save.pending() || self.dirty() {
            Some("saving")
        } else if self.saved_once {
            Some("saved")
        } else {
            None
        }
    }
}

/// The Lead card: the project's harness and Remote Control, read from the same queries the dock uses.
struct LeadCard {
    leads: Entity<Query<(), Vec<LeadView>>>,
    /// The writer of `lead.projects`, the same one the Settings page used.
    store: Entity<crate::settings_store::Settings>,
    save: Save,
}

struct Health {
    read: Load<BackendHealth>,
    checking: bool,
    runs: u64,
}

pub struct ProjectSettings {
    path: String,
    nav: WeakEntity<Navigation>,
    connection: Entity<Connection>,
    io: Io,
    this: WeakEntity<Self>,
    detail: Load<ProjectInspection>,
    /// Git-backed projects only, made once the detail lands.
    files: Option<Files>,
    types: Option<Types>,
    lead: LeadCard,
    scripts: Scripts,
    merge_method: Option<MergeCard>,
    health: Health,
    icon: icon::IconCard,
    body: ScrollHandle,
    page: view::Page,
    focus: FocusHandle,
    read_only: bool,
    scroll_check_passes: u8,
    last_view: Option<(gpui::Size<gpui::Pixels>, gpui::Pixels)>,
    _subs: Vec<Subscription>,
}

fn script(s: &ScriptSettings, kind: ScriptSlot) -> &str {
    match kind {
        ScriptSlot::Setup => &s.setup,
        ScriptSlot::Run => &s.run,
        ScriptSlot::Archive => &s.archive,
        ScriptSlot::Check => s.check.as_deref().unwrap_or(""),
    }
}

fn with_script(s: &ScriptSettings, kind: ScriptSlot, value: String) -> ScriptSettings {
    let mut next = s.clone();
    match kind {
        ScriptSlot::Setup => next.setup = value,
        ScriptSlot::Run => next.run = value,
        ScriptSlot::Archive => next.archive = value,
        ScriptSlot::Check => next.check = Some(value),
    }
    next
}

fn script_differs(a: &ScriptSettings, b: &ScriptSettings) -> bool {
    a.setup != b.setup
        || a.run != b.run
        || a.archive != b.archive
        || script(a, ScriptSlot::Check) != script(b, ScriptSlot::Check)
}

const RULES_FILE: &str = ".claude/agents/lead-engineer.md";

fn is_git(detail: &Load<ProjectInspection>) -> bool {
    detail.ready().is_some_and(|d| d.project.source.is_git())
}

impl ProjectSettings {
    fn new(
        path: &str,
        nav: &Navigation,
        nav_weak: WeakEntity<Navigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            path: path.to_string(),
            nav: nav_weak,
            connection: nav.connection.clone(),
            io: nav.io.clone(),
            this: cx.weak_entity(),
            detail: Load::Loading,
            files: None,
            types: None,
            lead: LeadCard {
                leads: nav.leads.clone(),
                store: nav.services.settings.clone(),
                save: Save::Idle,
            },
            body: ScrollHandle::new(),
            page: view::Page::default(),
            scripts: Scripts {
                saved: Load::Loading,
                draft: None,
                editors: Vec::new(),
                save: Save::Idle,
                saved_once: false,
                sent: 0,
                check_in_flight: 0,
                pending: None,
                timer: None,
            },
            merge_method: None,
            health: Health {
                read: Load::Loading,
                checking: false,
                runs: 0,
            },
            icon: icon::IconCard::new(nav.sidebar.clone()),
            focus: cx.focus_handle(),
            read_only: false,
            scroll_check_passes: 0,
            last_view: None,
            _subs: vec![cx.on_release(|this: &mut Self, cx| this.flush(cx))],
        };
        let watched = [
            cx.observe(&this.lead.leads, |_, _, cx| cx.notify()),
            cx.observe(&this.lead.store, |_, _, cx| cx.notify()),
            cx.observe(&this.icon.sidebar, |_, _, cx| cx.notify()),
        ];
        this._subs.extend(watched);
        this.load_detail(window, cx);
        this.check(window, cx);
        this
    }

    fn new_read_only(
        path: Option<&str>,
        nav: &Navigation,
        nav_weak: WeakEntity<Navigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            path: path.unwrap_or_default().to_string(),
            nav: nav_weak,
            connection: nav.connection.clone(),
            io: nav.io.clone(),
            this: cx.weak_entity(),
            detail: Load::Loading,
            files: None,
            types: None,
            lead: LeadCard {
                leads: nav.leads.clone(),
                store: nav.services.settings.clone(),
                save: Save::Idle,
            },
            body: ScrollHandle::new(),
            page: view::Page::Scripts,
            scripts: Scripts {
                saved: Load::Loading,
                draft: None,
                editors: Vec::new(),
                save: Save::Idle,
                saved_once: false,
                sent: 0,
                check_in_flight: 0,
                pending: None,
                timer: None,
            },
            merge_method: None,
            health: Health {
                read: Load::Loading,
                checking: false,
                runs: 0,
            },
            icon: icon::IconCard::new(nav.sidebar.clone()),
            focus: cx.focus_handle(),
            read_only: true,
            scroll_check_passes: 2,
            last_view: None,
            _subs: Vec::new(),
        };
        match path {
            Some(_) => this.load_detail(window, cx),
            None => {
                let sample = crate::features::tour::practice::sample_project_inspection();
                this.path = sample.project.path.clone();
                this.detail = Load::Ready(sample);
                this.merge_method = Some(MergeCard {
                    read: Load::Ready(MergeMethod::Squash),
                    save: Save::Idle,
                });
                this.scripts.saved = Load::Ready(ScriptSettings {
                    check: Some("cargo test".to_string()),
                    ..ScriptSettings::default()
                });
                this.seed_scripts(window, cx);
            }
        }
        this
    }

    /// Runs `call` on the io thread with the live client, then `done` here.
    fn call<T, Fut>(
        &self,
        call: impl FnOnce(Arc<RpcClient>, String) -> Fut + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, UiError>, &mut Window, &mut Context<Self>) + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, WireError>> + Send + 'static,
    {
        let path = self.path.clone();
        let landed = self.connection.read(cx).client().map(|c| {
            self.io
                .spawn(async move { call(c, path).await.map_err(UiError::from) })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match landed {
                Some(landed) => landed.await.unwrap_or_else(|_| Err(UiError::cancelled())),
                None => Err(UiError::disconnected()),
            };
            let _ = this.update_in(cx, |this, window, cx| done(this, result, window, cx));
        })
        .detach();
    }

    fn load_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.call(
            |c, path| async move { c.get_project(path).await },
            |this, result, window, cx| {
                let missing = |path: &str| {
                    UiError::from(AppError::from(CoreError::ProjectNotFound {
                        path: path.to_string(),
                    }))
                };
                this.detail = result
                    .and_then(|found| found.ok_or_else(|| missing(&this.path)))
                    .into();
                this.mount(window, cx);
                cx.notify();
            },
            window,
            cx,
        );
    }

    /// The cards, as `ProjectSettingsDialog` mounts them once the detail lands.
    fn mount(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail.ready().is_none() {
            return;
        }
        if self.read_only {
            if is_git(&self.detail) && self.merge_line_enabled(cx) {
                self.merge_method = Some(MergeCard {
                    read: Load::Loading,
                    save: Save::Idle,
                });
                self.load_merge_method(window, cx);
            }
            self.load_scripts(window, cx);
            return;
        }
        if is_git(&self.detail) {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(".env, certs/, config/*.local.json")
            });
            self._subs.push(cx.subscribe_in(
                &input,
                window,
                |this, _, e: &InputEvent, window, cx| match e {
                    InputEvent::PressEnter { .. } => this.add_pattern(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ));
            self.files = Some(Files {
                list: Load::Loading,
                save: Save::Idle,
                input,
                scroll: ScrollHandle::new(),
            });
            let editor = cx.new(|cx| {
                BranchTypes::new(
                    Scope {
                        id: "psettings-types",
                        description:
                            "Customize the branch types for what you're working on in this repo.",
                        look: Look::Dialog,
                    },
                    cx,
                )
            });
            self._subs.push(cx.subscribe_in(
                &editor,
                window,
                |this, _, Commit(next), window, cx| this.save_types(next.clone(), window, cx),
            ));
            self.types = Some(Types {
                read: Load::Loading,
                save: Save::Idle,
                editor,
            });
            self.load_files(window, cx);
            self.load_types(window, cx);
            if self.merge_line_enabled(cx) {
                self.merge_method = Some(MergeCard {
                    read: Load::Loading,
                    save: Save::Idle,
                });
                self.load_merge_method(window, cx);
            }
        }
        self.load_scripts(window, cx);
    }

    pub(super) fn merge_line_enabled(&self, cx: &App) -> bool {
        if self.read_only {
            return true;
        }
        cx.try_global::<crate::services::Services>()
            .is_some_and(|s| s.merge_lines.read(cx).enabled(cx))
    }

    fn load_merge_method(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(feature = "test-support")]
        if let Some(method) = cx
            .try_global::<crate::services::Services>()
            .and_then(|s| s.merge_lines.read(cx).test_method(&self.path))
        {
            if let Some(card) = self.merge_method.as_mut() {
                card.read = Load::Ready(method);
            }
            cx.notify();
            return;
        }
        self.call(
            rpc_get_method,
            |this, result, _, cx| {
                if let Some(card) = this.merge_method.as_mut() {
                    card.read = result.into();
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    pub(super) fn save_merge_method(
        &mut self,
        method: MergeMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let Some(card) = self.merge_method.as_mut() else {
            return;
        };
        if card.save.pending() || card.read.ready() == Some(&method) {
            return;
        }
        #[cfg(feature = "test-support")]
        if let Some(services) = cx.try_global::<crate::services::Services>().cloned() {
            let res = services
                .merge_lines
                .update(cx, |ml, cx| ml.test_set_method(&self.path, method, cx));
            if let Some(result) = res {
                if let Some(card) = self.merge_method.as_mut() {
                    match result {
                        Ok(()) => {
                            card.read = Load::Ready(method);
                            card.save = Save::Idle;
                        }
                        Err(e) => card.save = Save::Failed(e),
                    }
                }
                cx.notify();
                return;
            }
        }
        card.save = Save::Pending;
        self.call(
            move |c, path| rpc_set_method(c, path, method),
            move |this, result, _, cx| {
                if let Some(card) = this.merge_method.as_mut() {
                    match result {
                        Ok(()) => {
                            card.read = Load::Ready(method);
                            card.save = Save::Idle;
                        }
                        Err(e) => card.save = Save::Failed(e),
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    /// The project's own harness choice; `None` follows the global one.
    fn set_harness(
        &mut self,
        harness: Option<Harness>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        self.lead.save = Save::Pending;
        self.call(
            move |c, path| async move {
                let features = c.server_features();
                if !features.lead_harness
                    || (harness.is_none() && !features.lead_harness_default)
                    || harness.is_some_and(|h| !features.supports_lead_harness(h.as_str()))
                {
                    return Err(AppError::server_unavailable_with(
                        "This Hyprlayer server can't change the Lead's engine.",
                        "Update it from the Hyprlayer server panel.",
                    )
                    .into());
                }
                // server-compat: gated on lead_harness
                c.set_lead_harness(path, harness).await
            },
            |this, result, _, cx| {
                this.lead.save = result.err().map_or(Save::Idle, Save::Failed);
                this.lead.leads.update(cx, |q, cx| q.invalidate(cx));
                this.lead.store.update(cx, |s, cx| s.refresh(cx));
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn set_remote_control(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.lead.save = Save::Pending;
        self.call(
            move |c, path| async move { c.set_lead_remote_control(path, enabled).await },
            |this, result, _, cx| {
                this.lead.save = result.err().map_or(Save::Idle, Save::Failed);
                this.lead.leads.update(cx, |q, cx| q.invalidate(cx));
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    /// Whether the Lead also follows the project's own rules file (`InheritAndFile`).
    fn follows_rules_file(&self, cx: &App) -> Option<bool> {
        let lead = self.lead.store.read(cx).view()?.agent_control.lead?;
        let scope = lead.projects.get(&self.path).copied().unwrap_or_default();
        Some(scope == LeadRuleScope::InheritAndFile)
    }

    /// `openRules`: the project's rules file in its default app, or a toast saying why not. The app
    /// never creates the file.
    fn open_rules_file(&self, cx: &mut App) {
        let toast = |why: String, cx: &mut App| {
            if let Some(nav) = cx
                .try_global::<crate::navigation::ShellServices>()
                .map(|s| s.nav.clone())
            {
                let _ = nav.update(cx, |n, cx| {
                    n.show_toast(
                        crate::navigation::Toast::new(
                            "Couldn't open the file",
                            crate::navigation::Tone::Bad,
                        )
                        .body(why),
                        cx,
                    )
                });
            }
        };
        if matches!(
            self.connection.read(cx).target(),
            hyprlayer_client::hosts::Target::Remote(_)
        ) {
            toast(
                format!("{RULES_FILE} lives on the remote host and can't be opened locally."),
                cx,
            );
            return;
        }
        let path = std::path::Path::new(&self.path).join(RULES_FILE);
        let check_path = path.clone();
        let exists = cx
            .background_executor()
            .spawn(async move { check_path.is_file() });
        cx.spawn(async move |cx| {
            let found = exists.await;
            cx.update(|cx| {
                let failed = if found {
                    crate::effects::try_run(
                        crate::effects::Effect::OpenPath { path, app: None },
                        cx,
                    )
                    .err()
                } else {
                    Some(format!("This project has no {RULES_FILE} yet."))
                };
                if let Some(why) = failed {
                    toast(why, cx);
                }
            });
        })
        .detach();
    }

    fn set_follows_rules_file(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let path = self.path.clone();
        let scope = if on {
            LeadRuleScope::InheritAndFile
        } else {
            LeadRuleScope::InheritOnly
        };
        self.lead.store.update(cx, |store, cx| {
            store.save(
                move |a| {
                    if let Some(lead) = a.agent_control.lead.as_mut() {
                        lead.projects.insert(path.clone(), scope);
                    }
                },
                cx,
            )
        });
    }

    fn load_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.call(
            |c, path| async move { c.get_worktree_files(path).await },
            |this, result, _, cx| {
                if let Some(files) = this.files.as_mut() {
                    files.list = result.into();
                }
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn add_pattern(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(files) = self.files.as_ref() else {
            return;
        };
        let pattern = files.input.read(cx).value().trim().to_string();
        let list = files.list.ready().cloned().unwrap_or_default();
        if pattern.is_empty() || list.contains(&pattern) || files.save.pending() {
            return;
        }
        let input = files.input.clone();
        input.update(cx, |i, cx| i.set_value("", window, cx));
        self.save_files(list.into_iter().chain([pattern]).collect(), window, cx);
    }

    fn remove_pattern(&mut self, pattern: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(list) = self.files.as_ref().and_then(|f| f.list.ready()) else {
            return;
        };
        let next = list.iter().filter(|p| *p != pattern).cloned().collect();
        self.save_files(next, window, cx);
    }

    fn save_files(&mut self, next: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let Some(files) = self.files.as_mut() else {
            return;
        };
        files.save = Save::Pending;
        let before = files.list.ready().map_or(0, Vec::len);
        self.call(
            move |c, path| async move { c.set_worktree_files(path, next).await },
            move |this, result, _, cx| {
                if let Some(files) = this.files.as_mut() {
                    match result {
                        Ok(saved) => {
                            if saved.len() == before + 1 {
                                files.scroll.scroll_to_bottom();
                            }
                            files.list = Load::Ready(saved);
                            files.save = Save::Idle;
                        }
                        Err(error) => files.save = Save::Failed(error),
                    }
                }
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn load_types(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.call(
            |c, path| async move { c.get_branch_prefixes(path).await },
            |this, result, _, cx| {
                if let Some(types) = this.types.as_mut() {
                    types.read = result.into();
                }
                this.follow_types(cx);
            },
            window,
            cx,
        );
    }

    /// Pushes the repo's list into the editor; a pending or failed save keeps its draft.
    fn follow_types(&mut self, cx: &mut Context<Self>) {
        let Some(types) = self.types.as_ref() else {
            return;
        };
        let read = types.read.ready();
        let value = read.map(|r| r.repo.clone()).unwrap_or_default();
        let inherited = match read.map(|r| r.source) {
            Some(PrefixSource::Global) => "Your global types",
            _ => "Built-in types",
        };
        let fallback = read
            .filter(|r| r.source != PrefixSource::Repo)
            .map(|r| r.prefixes.clone())
            .unwrap_or_default();
        let reseed = matches!(types.save, Save::Idle);
        let disabled = types.save.pending();
        types.editor.update(cx, |e, cx| {
            e.follow(value, reseed, disabled, inherited, &fallback, cx)
        });
        cx.notify();
    }

    fn save_types(&mut self, next: Vec<BranchPrefix>, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let Some(types) = self.types.as_mut() else {
            return;
        };
        types.save = Save::Pending;
        self.follow_types(cx);
        self.call(
            move |c, path| async move { c.set_branch_prefixes(path, next).await },
            |this, result, window, cx| {
                let saved = result.is_ok();
                if let Some(types) = this.types.as_mut() {
                    match result {
                        // The re-read brings the source; the saved list shows meanwhile.
                        Ok(repo) => {
                            if let Load::Ready(read) = &mut types.read {
                                read.repo = repo;
                            }
                            types.save = Save::Idle;
                        }
                        Err(error) => types.save = Save::Failed(error),
                    }
                }
                this.follow_types(cx);
                if saved {
                    this.load_types(window, cx);
                }
            },
            window,
            cx,
        );
    }

    fn dismiss_types_error(&mut self, cx: &mut Context<Self>) {
        if let Some(types) = self.types.as_mut() {
            types.save = Save::Idle;
        }
        self.follow_types(cx);
    }

    fn sync_dock_scripts(&self, scripts: ScriptSettings, cx: &mut App) {
        let path = self.path.clone();
        let _ = self.nav.update(cx, |nav, cx| {
            nav.scripts
                .update(cx, |s, cx| s.set_settings(&path, scripts, cx));
        });
    }

    fn load_scripts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.call(
            |c, path| async move { c.get_scripts(path).await },
            |this, result, window, cx| {
                if !this.read_only
                    && let Ok(scripts) = &result
                {
                    this.sync_dock_scripts(scripts.clone(), cx);
                }
                this.scripts.saved = result.into();
                this.seed_scripts(window, cx);
                cx.notify();
            },
            window,
            cx,
        );
    }

    fn seed_scripts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(saved) = self.scripts.saved.ready().cloned() else {
            return;
        };
        if self.scripts.draft.is_some() {
            return;
        }
        let t = tokens(cx);
        let slots: &[ScriptSlot] =
            if self.read_only || (self.is_git_backed() && self.merge_line_enabled(cx)) {
                &MERGE_SLOTS
            } else {
                &BASE_SLOTS
            };
        let read_only = self.read_only;
        let editors = slots
            .iter()
            .map(|&kind| {
                let state = script::state(
                    script(&saved, kind),
                    view::placeholder(kind),
                    read_only,
                    &t,
                    window,
                    cx,
                );
                if !read_only {
                    self._subs.push(cx.subscribe_in(
                        &state,
                        window,
                        move |this, state, e: &InputEvent, _, cx| {
                            if matches!(e, InputEvent::Change) {
                                let value = state.read(cx).value().to_string();
                                let t = tokens(cx);
                                state.update(cx, |s, cx| script::highlight(s, &t, cx));
                                this.edit_script(kind, value, cx);
                            }
                        },
                    ));
                }
                (kind, state)
            })
            .collect();
        self.scripts.editors = editors;
        self.scripts.draft = Some(saved);
        if self.read_only {
            self.scroll_check_passes = 2;
        }
    }

    fn edit_script(&mut self, kind: ScriptSlot, value: String, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let Some(draft) = self.scripts.draft.as_ref() else {
            return;
        };
        if script(draft, kind) == value {
            return;
        }
        let next = with_script(draft, kind, value);
        self.scripts.draft = Some(next.clone());
        self.scripts.pending = Some(next);
        self.scripts.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE).await;
            let _ = this.update(cx, |this, cx| {
                this.scripts.timer = None;
                if let Some(next) = this.scripts.pending.take() {
                    this.save_scripts(next, cx);
                }
            });
        }));
        cx.notify();
    }

    /// Dismissing a refused save tries the draft again.
    fn retry_scripts(&mut self, cx: &mut Context<Self>) {
        self.scripts.save = Save::Idle;
        if let Some(next) = self.scripts.pending.take() {
            self.save_scripts(next, cx);
        }
        cx.notify();
    }

    fn save_scripts(&mut self, next: ScriptSettings, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.scripts.sent += 1;
        let seq = self.scripts.sent;
        self.scripts.save = Save::Pending;
        let Some(client) = self.connection.read(cx).client() else {
            self.scripts.pending = self.scripts.pending.take().or(Some(next));
            self.scripts.save = Save::Failed(UiError::disconnected());
            cx.notify();
            return;
        };
        let path = self.path.clone();
        let (sent, send_check) = self.scripts.wire_payload(&next);
        if send_check {
            self.scripts.check_in_flight += 1;
        }
        let landed = self
            .io
            .spawn(async move { client.set_scripts(path, sent).await.map_err(UiError::from) });
        cx.spawn(async move |this, cx| {
            let result = landed.await.unwrap_or_else(|_| Err(UiError::cancelled()));
            let _ = this.update(cx, |this, cx| {
                if send_check {
                    this.scripts.check_in_flight = this.scripts.check_in_flight.saturating_sub(1);
                }
                if send_check
                    && result.is_ok()
                    && let Load::Ready(saved) = &mut this.scripts.saved
                {
                    saved.check = next.check.clone();
                }
                let newest = seq == this.scripts.sent;
                match result {
                    Ok(()) if newest => {
                        this.sync_dock_scripts(next.clone(), cx);
                        this.scripts.saved = Load::Ready(next);
                        this.scripts.save = Save::Idle;
                        this.scripts.saved_once = true;
                    }
                    // Re-armed, so a close or a dismiss sends the edit again.
                    Err(error) if newest => {
                        this.scripts.pending = this.scripts.pending.take().or(Some(next));
                        this.scripts.save = Save::Failed(error);
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The unmount effect: an armed autosave sends now, even as the dialog goes away.
    fn flush(&mut self, cx: &mut App) {
        if self.read_only {
            return;
        }
        self.scripts.timer = None;
        let (Some(next), Some(client)) = (
            self.scripts.pending.take(),
            self.connection.read(cx).client(),
        ) else {
            return;
        };
        let path = self.path.clone();
        let (sent, _) = self.scripts.wire_payload(&next);
        self.sync_dock_scripts(next, cx);
        // Detached: the send outlives the dialog.
        drop(
            self.io
                .spawn(async move { client.set_scripts(path, sent).await }),
        );
    }

    /// `Run checks`: re-reads health, keeping the last answer on screen until it lands.
    fn check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.health.checking {
            return;
        }
        self.health.checking = true;
        self.call(
            |c, path| async move { c.run_backend_health(path).await },
            |this, result, _, cx| {
                this.health.read = result.into();
                this.health.checking = false;
                this.health.runs += 1;
                cx.notify();
            },
            window,
            cx,
        );
        cx.notify();
    }

    /// The selected section, or the first when a plain folder has no such section.
    fn pages(&self, cx: &App) -> Vec<view::Page> {
        view::pages(
            self.is_git_backed(),
            self.icons_available(cx),
            self.merge_line_enabled(cx),
        )
    }

    fn current_page(&self, cx: &App) -> view::Page {
        let pages = self.pages(cx);
        pages
            .iter()
            .copied()
            .find(|p| *p == self.page)
            .unwrap_or(pages[0])
    }

    /// Shows `page` from its top. Focus leaves for the dialog, since the field that held it may be gone.
    fn select(&mut self, page: view::Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.page = page;
        self.body.set_offset(gpui::Point::default());
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn is_git_backed(&self) -> bool {
        is_git(&self.detail)
    }

    fn lead_view<'a>(&'a self, cx: &'a App) -> Option<&'a LeadView> {
        self.lead
            .leads
            .read(cx)
            .last()?
            .iter()
            .find(|l| l.project_path == self.path)
    }

    fn lead_settings(&self, cx: &App) -> hyprlayer_core::settings::LeadSettings {
        self.lead
            .store
            .read(cx)
            .view()
            .map(|s| s.agent_control.lead())
            .unwrap_or_default()
    }

    pub(super) fn server_features(&self, cx: &App) -> hyprlayer_proto::Features {
        self.connection
            .read(cx)
            .server_features()
            .unwrap_or_default()
    }

    /// The harness set for this project alone; `None` when it follows the global one.
    fn own_harness(&self, cx: &App) -> Option<Harness> {
        self.lead_settings(cx)
            .project_harnesses
            .get(&self.path)
            .copied()
            .filter(|h| h.supports_lead())
    }

    fn global_harness(&self, cx: &App) -> Harness {
        self.lead_settings(cx)
            .harness
            .filter(|h| h.supports_lead())
            .unwrap_or_default()
    }

    pub fn dump(&self, cx: &App) -> Value {
        let error = |e: Option<&UiError>| e.map(|e| e.message.clone());
        let detail = self.detail.ready();
        json!({
            "path": self.path,
            "title": view::heading(detail),
            "subtitle": detail.map(|d| &d.project.path),
            "detail": {
                "state": self.detail.state(),
                "error": error(self.detail.error()),
                "gitBacked": detail.map(|d| d.project.source.is_git()),
                "storage": detail.map(view::storage_label),
                "profile": detail.and_then(|d| d.project.profile.clone()),
                "thoughtsRoot": detail.and_then(|d| d.thoughts_root.clone()),
            },
            "files": self.files.as_ref().map(|f| json!({
                "state": f.list.state(),
                "error": error(f.list.error()),
                "patterns": f.list.ready(),
                "draft": f.input.read(cx).value().to_string(),
                "saving": f.save.pending(),
                "saveError": error(f.save.error()),
            })),
            "types": self.types.as_ref().map(|t| json!({
                "state": t.read.state(),
                "error": error(t.read.error()),
                "source": t.read.ready().map(|r| r.source),
                "repo": t.read.ready().map(|r| &r.repo),
                "saving": t.save.pending(),
                "saveError": error(t.save.error()),
                "editor": t.editor.read(cx).dump(cx),
            })),
            "lead": {
                "harness": self.own_harness(cx),
                "globalHarness": self.global_harness(cx),
                "remoteControl": self.lead_view(cx).map(|l| crate::features::lead::harness::remote_control_setting(Some(&l)).on),
                "followsRulesFile": self.follows_rules_file(cx),
                "saving": self.lead.save.pending(),
                "saveError": error(self.lead.save.error()),
            },
            "section": self.current_page(cx).id(),
            "icon": self.icon_dump(cx),
            "scripts": {
                "state": self.scripts.saved.state(),
                "error": error(self.scripts.saved.error()),
                "saved": self.scripts.saved.ready(),
                "draft": self.scripts.draft,
                "shown": self
                    .scripts
                    .editors
                    .iter()
                    .map(|(slot, state)| {
                        (
                            slot.as_str().to_string(),
                            Value::String(state.read(cx).value().to_string()),
                        )
                    })
                    .collect::<serde_json::Map<String, Value>>(),
                "status": self.scripts.status(),
                "pending": self.scripts.pending.is_some(),
                "saveError": error(self.scripts.save.error()),
            },
            "mergeMethod": self.merge_method.as_ref().map(|m| json!({
                "state": m.read.state(),
                "value": m.read.ready(),
                "error": error(m.read.error()),
                "saving": m.save.pending(),
                "saveError": error(m.save.error()),
            })),
            "health": {
                "state": self.health.read.state(),
                "error": error(self.health.read.error()),
                "checking": self.health.checking,
                "runs": self.health.runs,
                "checks": self.health.read.ready().map(|h| h.checks.iter().map(|c| json!({
                    "id": c.id,
                    "label": c.label,
                    "status": view::status_label(c.status),
                    "detail": c.detail,
                    "remedy": c.remedy,
                })).collect::<Vec<_>>()),
            },
        })
    }
}

impl Navigation {
    /// `ProjectSettingsDialog` for `path`, one at a time.
    pub fn project_settings(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_practice(cx) {
            return;
        }
        if self
            .project_settings_dialog
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some()
        {
            return;
        }
        let nav_weak = cx.weak_entity();
        let settings = cx.new(|cx| ProjectSettings::new(path, self, nav_weak, window, cx));
        self.project_settings_dialog = Some(settings.downgrade());
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let flush = settings.downgrade();
            let content = settings.clone();
            // `Dialog seams`: the header and body draw their own padding and rule.
            // One height for every section, so switching never resizes it; the dialog's own max_h
            // keeps it inside a short window, and the section body scrolls.
            sized(dialog, Size::X4, window)
                .h(zpx(720.0))
                .centered()
                .close_button(false)
                .p_0()
                .rounded(zpx(5.0))
                .bg(t.panel)
                // `Dialog` has no confirm: Enter belongs to the field it was typed in.
                .on_ok(|_, _, _| false)
                .on_close(move |_, _, cx| {
                    let _ = flush.update(cx, |s, cx| s.flush(cx));
                })
                .content(move |c, _, _| c.p_0().min_h_0().child(content.clone()))
        });
    }

    pub(crate) fn open_tour_project_settings(
        &mut self,
        path: Option<&str>,
        on_close: impl Fn(&mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ProjectSettings> {
        let nav_weak = cx.weak_entity();
        let settings =
            cx.new(|cx| ProjectSettings::new_read_only(path, self, nav_weak, window, cx));
        self.project_settings_dialog = Some(settings.downgrade());
        let on_close = std::rc::Rc::new(on_close);
        hyprlayer_ui::dialog::open(window, cx, move |dialog, window, cx| {
            let t = tokens(cx);
            let content = settings.clone();
            let on_close = on_close.clone();
            sized(dialog, Size::X4, window)
                .h(zpx(720.0))
                .centered()
                .overlay_closable(false)
                .close_button(false)
                .p_0()
                .rounded(zpx(5.0))
                .bg(t.panel)
                .on_ok(|_, _, _| false)
                .on_close(move |_, _, cx| on_close(cx))
                .content(move |c, _, _| c.p_0().min_h_0().child(content.clone()))
        });
        self.project_settings_dialog
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .expect("tour project settings dialog")
    }
}
