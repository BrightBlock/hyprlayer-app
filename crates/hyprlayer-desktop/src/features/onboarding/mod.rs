mod clis;
mod lead;
mod thoughts;
mod view;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable as _, Subscription, Task, WeakEntity, Window,
};
use gpui_component::WindowExt as _;
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_client::hosts::Target;
use hyprlayer_client::setup::{
    self, ConflictAction, InstallItem, SetupStart, SetupStep, all_agents_linked,
    cli_ready_for_linking, default_conflict_action, default_lead_selection, edited_agent_paths,
    first_available_method, harness_kind, has_unsettled_conflicts, initial_step, install_queue,
    lead_can_next, next_step, step_done, unsettled_conflicts,
};
use hyprlayer_core::Harness;
use hyprlayer_core::hyprcli::SETUP_CLI;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState};
use hyprlayer_core::runtime::projects::{
    BootstrapResult, ConfigSummary, ThoughtsProbe, ThoughtsSource,
};
use hyprlayer_core::runtime::settings_service::{
    CliInstallMethod, CliInstallMethodId, ToolInstallMethods,
};
use hyprlayer_core::runtime::setup::{FolderProblem, SetupStatus, ThoughtsStatus};
use hyprlayer_core::storage_path::PathStyle;
use serde_json::{Value, json};

use crate::connection::{Focused, Notice};
use crate::error::UiError;
use crate::features::hosts::{Hosts, HostsEvent};
use crate::features::projects::path;
use crate::features::terminal::{Kind, SetupCommand, TerminalView};
use crate::navigation::Navigation;
use crate::query::Query;
use crate::services::Services;

pub struct Close;

const SLOW: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Create,
    Clone,
    Disk,
}

#[derive(Clone, Debug)]
pub(super) struct InstallFailure {
    pub(super) kind: BinaryKind,
    pub(super) is_update: bool,
    pub(super) manager: String,
    pub(super) message: String,
    pub(super) output: Option<String>,
    pub(super) show_output: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PendingCliUpdate {
    pub(super) method_id: Option<CliInstallMethodId>,
    pub(super) manager: String,
    pub(super) target: String,
    pub(super) output: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct BackupNotice {
    pub(super) count: usize,
    pub(super) first_name: String,
    pub(super) folder: PathBuf,
}

#[derive(Clone, Debug)]
pub(super) struct LinkFailure {
    pub(super) message: String,
    pub(super) detail: Option<String>,
    pub(super) output: Option<String>,
    pub(super) show_output: bool,
}

#[derive(Default)]
pub(super) struct ClisState {
    pub(super) methods_loading: bool,
    pub(super) cli_methods: Option<Result<Vec<CliInstallMethod>, UiError>>,
    pub(super) tool_methods: Option<Result<Vec<ToolInstallMethods>, UiError>>,
    pub(super) ticked: Vec<BinaryKind>,
    pub(super) active_manager: Option<(CliInstallMethodId, String)>,
    pub(super) queue: Vec<InstallItem>,
    pub(super) current: Option<InstallItem>,
    pub(super) failed_method: Option<CliInstallMethodId>,
    pub(super) failed_self_update: bool,
    pub(super) failures: Vec<InstallFailure>,
    pub(super) pending_cli_update: Option<PendingCliUpdate>,
    pub(super) terminal_cli_update: Option<PendingCliUpdate>,
    pub(super) last_cli_version: Option<String>,
    pub(super) terminal: Option<(String, Entity<TerminalView>)>,
    pub(super) terminal_exited: bool,
    pub(super) apple_poll: Option<Task<()>>,
    pub(super) linking: bool,
    pub(super) auto_linked: bool,
    pub(super) link_error: Option<LinkFailure>,
    pub(super) unchecked_error: Option<UiError>,
    pub(super) edited_paths: Vec<String>,
    pub(super) edited_changed: bool,
    pub(super) replacing_edited: bool,
    pub(super) conflict_choices: HashMap<String, ConflictAction>,
    pub(super) backup_before_replace: bool,
    pub(super) resolving: bool,
    pub(super) resolve_error: Option<UiError>,
    pub(super) resolve_needs_reinstall: bool,
    pub(super) backup_notice: Option<BackupNotice>,
    pub(super) locating: Option<BinaryKind>,
    pub(super) locate_error: Option<String>,
    pub(super) copied: Option<(BinaryKind, CliInstallMethodId)>,
}

impl ClisState {
    fn new() -> Self {
        Self {
            backup_before_replace: true,
            ..Self::default()
        }
    }

    pub(super) fn installing(&self) -> bool {
        self.current.is_some()
            || self.terminal.is_some() && !self.terminal_exited
            || self.apple_poll.is_some()
    }
}

#[derive(Default)]
pub(super) struct LeadState {
    pub(super) selected: Option<Harness>,
    pub(super) picked_by_user: bool,
    pub(super) installing: Option<Harness>,
    pub(super) install_error: Option<(Harness, String)>,
    pub(super) saving: bool,
    pub(super) save_error: Option<UiError>,
    pub(super) signing_in: bool,
}

struct SetupRead {
    status: SetupStatus,
    probe: Result<ThoughtsProbe, UiError>,
    login: Option<String>,
    folder: Folder,
}

#[derive(Clone)]
struct Folder {
    mode: Mode,
    path: Option<String>,
    problem: Result<Option<FolderProblem>, UiError>,
}

pub(super) struct ThoughtsState {
    pub(super) probe: Option<Result<ThoughtsProbe, UiError>>,
    folder: Option<Folder>,
    pub(super) mode: Option<Mode>,
    pub(super) create: Entity<InputState>,
    pub(super) disk: Entity<InputState>,
    pub(super) url: Entity<InputState>,
    pub(super) location: Entity<InputState>,
    pub(super) folder_problem: Option<FolderProblem>,
    pub(super) checked_path: Option<String>,
    pub(super) checking_path: bool,
    pub(super) busy: bool,
    pub(super) error: Option<UiError>,
}

pub struct Onboarding {
    pub(super) start: SetupStart,
    pub(super) services: Services,
    pub(super) bootstrap: Entity<Query<(), BootstrapResult>>,
    pub(super) hosts: Entity<Hosts>,
    pub(super) nav: WeakEntity<Navigation>,
    pub(super) status: Option<SetupStatus>,
    pub(super) status_error: Option<UiError>,
    pub(super) cli_updating: bool,
    pub(super) unsupported: bool,
    pub(super) update_server_error: Option<String>,
    pub(super) step: SetupStep,
    pub(super) step_resolved: bool,
    slow: bool,
    pub(super) skipped: HashSet<SetupStep>,
    pub(super) name: Entity<InputState>,
    pub(super) prefilled: bool,
    pub(super) login: Option<String>,
    pub(super) clis: ClisState,
    pub(super) lead: LeadState,
    pub(super) thoughts: ThoughtsState,
    pub(super) focus: FocusHandle,
    pending: Vec<(Entity<InputState>, String)>,
    status_seq: u64,
    folder_seq: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Close> for Onboarding {}

fn input(
    window: &mut Window,
    cx: &mut Context<Onboarding>,
    placeholder: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.to_string();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
}

pub(super) fn value(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().to_string()
}

fn browse_start(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.ends_with(['/', '\\']) {
        return Some(trimmed.to_string());
    }
    let cut = trimmed.rfind(['/', '\\'])?;
    let parent = &trimmed[..=cut];
    if parent == "~/" || parent == r"~\" {
        return None;
    }
    Some(parent.to_string())
}

fn locate_title(kind: BinaryKind) -> &'static str {
    match kind {
        BinaryKind::Hyprlayer => "Locate hyprlayer",
        BinaryKind::Git => "Locate git",
        BinaryKind::Claude => "Locate claude",
        BinaryKind::Codex => "Locate codex",
        BinaryKind::Antigravity => "Locate agy",
        BinaryKind::OpenCode => "Locate opencode",
        BinaryKind::Gh => "Locate gh",
        BinaryKind::Ollama => "Locate ollama",
    }
}

fn parse_edited_from_message(message: &str) -> Vec<String> {
    message
        .split_once(": ")
        .map(|(_, rest)| {
            rest.split(", ")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn first_folder(
    thoughts: &ThoughtsStatus,
    probe: &Result<ThoughtsProbe, UiError>,
) -> (Mode, Option<String>) {
    match (thoughts, probe) {
        (
            ThoughtsStatus::Ready {
                backend_kind,
                path: Some(path),
            },
            _,
        ) if backend_kind == "git" => (Mode::Disk, Some(path.clone())),
        (ThoughtsStatus::Unreachable { path, .. }, _) => (Mode::Disk, Some(path.clone())),
        (ThoughtsStatus::Ready { .. }, _) => (Mode::Create, None),
        (_, Ok(p)) if p.is_git_repo => (Mode::Disk, Some(p.default_path.clone())),
        (_, Ok(p)) => (Mode::Create, Some(p.default_path.clone())),
        (_, Err(_)) => (Mode::Create, Some("~/thoughts".into())),
    }
}

fn default_thoughts_placeholders(windows_server: bool) -> (&'static str, &'static str) {
    if windows_server {
        (r"~\thoughts", r"C:\path\to\your\repo")
    } else {
        ("~/thoughts", "/path/to/your/repo")
    }
}

impl Onboarding {
    pub fn new(
        start: SetupStart,
        read: Option<SetupStatus>,
        services: Services,
        hosts: Entity<Hosts>,
        nav: WeakEntity<Navigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let bootstrap = services.bootstrap.clone();
        let name = input(window, cx, "e.g. alice");
        let windows_server = services
            .connection
            .read(cx)
            .client()
            .and_then(|c| c.server_os().and_then(PathStyle::for_os))
            == Some(PathStyle::Windows);
        let (default_placeholder, repo_placeholder) = default_thoughts_placeholders(windows_server);
        let thoughts = ThoughtsState {
            probe: None,
            folder: None,
            mode: None,
            create: input(window, cx, default_placeholder),
            disk: input(window, cx, repo_placeholder),
            url: input(window, cx, "https://github.com/user/thoughts.git"),
            location: input(window, cx, default_placeholder),
            folder_problem: None,
            checked_path: None,
            checking_path: false,
            busy: false,
            error: None,
        };
        let me = cx.entity().downgrade();
        let connection = services.connection.clone();
        let initial = match start {
            SetupStart::At(step) => step,
            SetupStart::Unfinished | SetupStart::Rerun => SetupStep::Clis,
        };
        let subscriptions: Vec<Subscription> = [
            cx.observe(&bootstrap, |this, _, cx| {
                this.prefill(cx);
                cx.notify();
            }),
            cx.observe(&hosts, |this, hosts, cx| {
                if hosts.read(cx).updating {
                    this.update_server_error = None;
                }
                cx.notify();
            }),
            cx.subscribe(&hosts, |this, _, event: &HostsEvent, cx| {
                if let HostsEvent::Toast { message, bad: true } = event {
                    this.update_server_error = Some(message.clone());
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &connection,
                window,
                |this, _, notice: &Notice, window, cx| match notice {
                    Notice::Connected | Notice::EventsMissed => {
                        this.update_server_error = None;
                        this.refresh_status(window, cx);
                        this.ensure_methods(cx);
                        if this.step == SetupStep::Thoughts {
                            this.check_active_folder(cx);
                        }
                    }
                    Notice::Runtime(event) => match event.as_ref() {
                        RuntimeEvent::BinariesChanged => {
                            this.cli_updating = false;
                            this.refresh_status(window, cx);
                        }
                        RuntimeEvent::ConfigChanged | RuntimeEvent::SettingsChanged => {
                            this.refresh_status(window, cx);
                        }
                        _ => {}
                    },
                    Notice::Lost => {
                        this.thoughts.checking_path = false;
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(&connection, window, |this, _, _: &Focused, window, cx| {
                this.refresh_status(window, cx);
                if this.step == SetupStep::Thoughts {
                    this.check_active_folder(cx);
                }
            }),
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. }
                        if this.can_submit_thoughts(cx) && !this.thoughts_ready() =>
                    {
                        this.set_up(cx);
                        let _ = window;
                    }
                    _ => {}
                },
            ),
            cx.intercept_keystrokes(move |event, window, cx| {
                if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
                    return;
                }
                let k = &event.keystroke;
                let bare = !k.modifiers.modified();
                let Some(me) = me.upgrade() else { return };
                let (field, terminal) = me.read(cx).typing(window, cx);
                let dialog_open = window.has_active_dialog(cx)
                    || window.has_active_sheet(cx)
                    || me.read(cx).hosts.read(cx).confirm.is_some()
                    || me.read(cx).hosts.read(cx).dialog_visible(cx);
                if !bare || terminal || dialog_open {
                    return;
                }
                let wizard_focused = window
                    .focused(cx)
                    .as_ref()
                    .is_none_or(|f| *f == me.read(cx).focus);
                match (k.key.as_str(), field) {
                    ("escape", _) => {
                        me.update(cx, |this, cx| this.exit(cx));
                        cx.stop_propagation();
                    }
                    ("left" | "right", false) if me.read(cx).step == SetupStep::Lead => {
                        let back = k.key == "left";
                        me.update(cx, |this, cx| this.cycle_lead(back, cx));
                        cx.stop_propagation();
                    }
                    ("left" | "right", false) if me.read(cx).step == SetupStep::Thoughts => {
                        let back = k.key == "left";
                        me.update(cx, |this, cx| this.cycle_thoughts_mode(back, window, cx));
                        cx.stop_propagation();
                    }
                    ("enter", false) if wizard_focused => {
                        let step = me.read(cx).step;
                        let acted = match step {
                            SetupStep::Clis | SetupStep::Lead if me.read(cx).can_continue(cx) => {
                                me.update(cx, |this, cx| this.next(window, cx));
                                true
                            }
                            SetupStep::Thoughts
                                if me.read(cx).can_submit_thoughts(cx)
                                    && !me.read(cx).thoughts_ready() =>
                            {
                                me.update(cx, |this, cx| this.set_up(cx));
                                true
                            }
                            _ => false,
                        };
                        if acted {
                            cx.stop_propagation();
                        }
                    }
                    _ => {}
                }
            }),
        ]
        .into_iter()
        .chain(
            [
                &thoughts.create,
                &thoughts.disk,
                &thoughts.url,
                &thoughts.location,
            ]
            .into_iter()
            .map(|field| {
                cx.subscribe(field, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.check_active_folder(cx);
                        cx.notify();
                    }
                })
            }),
        )
        .collect();
        let mut this = Self {
            start,
            services,
            bootstrap,
            hosts,
            nav,
            status: None,
            status_error: None,
            cli_updating: false,
            unsupported: false,
            update_server_error: None,
            step: initial,
            step_resolved: false,
            slow: false,
            skipped: HashSet::new(),
            name,
            prefilled: false,
            login: None,
            clis: ClisState::new(),
            lead: LeadState::default(),
            thoughts,
            focus: cx.focus_handle(),
            pending: Vec::new(),
            status_seq: 0,
            folder_seq: 0,
            _subscriptions: subscriptions,
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |this, cx| {
                this.slow = true;
                cx.notify();
            });
        })
        .detach();
        this.load_status(read, window, cx);
        this.ensure_methods(cx);
        this
    }

    pub(super) fn known(&self) -> bool {
        self.unsupported
            || self.cli_updating
            || self.status.is_some()
            || self.status_error.is_some()
    }

    pub fn settled(&self) -> bool {
        let filling = self.clis.methods_loading || self.clis.linking;
        self.known() && (self.slow || self.step != SetupStep::Clis || !filling)
    }

    pub fn slow(&self) -> bool {
        self.slow
    }

    pub(super) fn supports_setup_status(&self, cx: &App) -> Option<bool> {
        self.services
            .connection
            .read(cx)
            .client()
            .map(|c| c.server_features().setup_status)
    }

    pub(super) fn can_install_tools(&self, cx: &App) -> bool {
        self.services
            .connection
            .read(cx)
            .client()
            .is_some_and(|c| c.server_features().tool_install)
    }

    pub(super) fn server_features(&self, cx: &App) -> hyprlayer_proto::Features {
        self.services
            .connection
            .read(cx)
            .server_features()
            .unwrap_or_default()
    }

    pub(super) fn is_windows_server(&self, cx: &App) -> bool {
        self.services
            .connection
            .read(cx)
            .client()
            .and_then(|c| c.server_os().and_then(PathStyle::for_os))
            == Some(PathStyle::Windows)
    }

    pub(super) fn is_local_server(&self, cx: &App) -> bool {
        !matches!(
            self.services.connection.read(cx).target(),
            Target::Remote(_)
        )
    }

    pub(super) fn server_name(&self, cx: &App) -> String {
        match self.services.connection.read(cx).target() {
            Target::Own | Target::LocalProfile(_) => "This server".into(),
            Target::Remote(host) => host.label.clone(),
        }
    }

    pub(super) fn refresh_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_status(None, window, cx);
    }

    fn load_status(
        &mut self,
        read: Option<SetupStatus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.supports_setup_status(cx) {
            Some(false) => {
                self.unsupported = true;
                cx.notify();
                return;
            }
            None => return,
            Some(true) => {
                self.unsupported = false;
            }
        }
        self.status_seq += 1;
        let seq = self.status_seq;
        let weak_window = window.window_handle();
        self.services.call(
            |c| async move {
                let status = async {
                    match read {
                        Some(status) => Ok(status),
                        // server-compat: gated on setup_status
                        None => c.get_setup_status().await,
                    }
                };
                let (status, probe, login) =
                    tokio::join!(status, c.probe_default_thoughts(), c.default_username(),);
                let status = status?;
                let probe = probe.map_err(UiError::from);
                let (mode, path) = first_folder(&status.thoughts, &probe);
                let problem = match path.clone() {
                    // server-compat: gated on setup_status
                    Some(path) => c.check_thoughts_location(path).await.map_err(UiError::from),
                    None => Ok(None),
                };
                Ok(SetupRead {
                    status,
                    probe,
                    login: login.ok(),
                    folder: Folder {
                        mode,
                        path,
                        problem,
                    },
                })
            },
            move |this: &mut Self, result, cx| {
                if this.status_seq != seq {
                    return;
                }
                match result {
                    Ok(read) => {
                        this.cli_updating = false;
                        this.status_error = None;
                        this.thoughts.probe = Some(read.probe);
                        this.thoughts.folder = Some(read.folder);
                        this.login = read.login.or(this.login.take());
                        this.prefill(cx);
                        this.apply_status(read.status, weak_window, cx);
                    }
                    Err(e) if e.code == "cli_updating" => {
                        this.cli_updating = true;
                        this.status_error = None;
                    }
                    Err(e) => {
                        this.status_error = Some(e);
                    }
                }
                cx.notify();
            },
            cx,
        );
    }

    fn prune_resolved_failures(&mut self, status: &SetupStatus) {
        let missing = |kind: BinaryKind| match kind {
            BinaryKind::Hyprlayer => status.cli.binary.state == BinaryState::Missing,
            BinaryKind::Git => status.git.binary.state == BinaryState::Missing,
            other => status
                .agents
                .iter()
                .find(|a| harness_kind(a.harness) == other)
                .is_some_and(|a| a.binary.state == BinaryState::Missing),
        };
        self.clis.failures.retain(|f| {
            if f.is_update {
                status.cli.binary.state == BinaryState::Ok && status.cli.update.is_some()
            } else {
                missing(f.kind)
            }
        });
        self.clis.ticked.retain(|k| missing(*k));
        if self.clis.failures.is_empty() {
            self.clis.failed_method = None;
            self.clis.failed_self_update = false;
        }
        if let Some((harness, _)) = &self.lead.install_error
            && status
                .agents
                .iter()
                .any(|a| a.harness == *harness && a.binary.state != BinaryState::Missing)
        {
            self.lead.install_error = None;
        }
    }

    fn note_cli_version(&mut self, status: &SetupStatus) {
        let Some(version) = status.cli.binary.version.as_deref() else {
            return;
        };
        if let Some(prev) = self.clis.last_cli_version.as_deref() {
            if prev != version {
                self.clis.auto_linked = false;
                self.clis.last_cli_version = Some(version.to_string());
            }
        } else {
            self.clis.last_cli_version = Some(version.to_string());
        }
    }

    fn evaluate_pending_cli_update(&mut self, status: &SetupStatus) {
        let Some(pending) = self.clis.pending_cli_update.take() else {
            return;
        };
        if setup::cli_update_reached(&status.cli, &pending.target) {
            self.clis.auto_linked = false;
            return;
        }
        let target = pending.target.trim_start_matches('v');
        let message = match status.cli.binary.version.as_deref() {
            Some(cur) => format!(
                "Still on v{} instead of v{target}.",
                cur.trim_start_matches('v')
            ),
            None => format!("Hyprlayer CLI is still older than v{target}."),
        };
        self.clis
            .failures
            .retain(|f| f.kind != BinaryKind::Hyprlayer);
        self.clis.failures.push(InstallFailure {
            kind: BinaryKind::Hyprlayer,
            is_update: true,
            manager: pending.manager,
            message,
            output: pending.output,
            show_output: false,
        });
        self.clis.failed_method = pending.method_id;
        self.clis.failed_self_update = pending.method_id.is_none();
    }

    fn apply_status(
        &mut self,
        status: SetupStatus,
        window: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        self.prune_resolved_failures(&status);
        self.note_cli_version(&status);
        self.evaluate_pending_cli_update(&status);
        let apple_finished =
            self.clis.apple_poll.is_some() && status.git.binary.state == BinaryState::Ok;
        if apple_finished {
            self.clis.apple_poll = None;
            if self.clis.current == Some(InstallItem::Tool(BinaryKind::Git)) {
                self.clis.current = None;
            }
        }
        for conflict in unsettled_conflicts(&status) {
            self.clis
                .conflict_choices
                .entry(conflict.path.clone())
                .or_insert_with(|| default_conflict_action(&conflict));
        }
        let edited = edited_agent_paths(&status);
        if !edited.is_empty() {
            self.clis.edited_paths = edited;
            self.clis.link_error = None;
        } else if status.agents_error.is_none() {
            self.clis.edited_paths.clear();
            self.clis.edited_changed = false;
        }
        if has_unsettled_conflicts(&status) {
            self.clis.link_error = None;
        }
        if all_agents_linked(&status) {
            self.clis.link_error = None;
            self.clis.unchecked_error = None;
            self.clis.edited_paths.clear();
            self.clis.edited_changed = false;
        }
        let features = self.server_features(cx);
        if !self.lead.picked_by_user
            || self
                .lead
                .selected
                .is_some_and(|h| !setup::server_supports_lead(h, &features))
        {
            self.lead.selected = default_lead_selection(&status, &features);
        }
        if !self.step_resolved {
            self.step_resolved = true;
            match initial_step(self.start, &status) {
                Some(step) => {
                    self.step = step;
                    if step == SetupStep::Thoughts {
                        self.enter_thoughts(cx);
                    }
                }
                None => {
                    self.status = Some(status);
                    self.exit(cx);
                    return;
                }
            }
        }
        self.status = Some(status);
        if apple_finished {
            let entity = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let _ = window.update(cx, |_, window, cx| {
                    if let Some(entity) = entity.upgrade() {
                        entity.update(cx, |this, cx| this.run_next_install(window, cx));
                    }
                });
            })
            .detach();
        }
        if self.step == SetupStep::Clis {
            self.maybe_auto_link(cx);
        }
    }

    pub(super) fn ensure_methods(&mut self, cx: &mut Context<Self>) {
        if self.supports_setup_status(cx) != Some(true) {
            return;
        }
        let can_tools = self.can_install_tools(cx);
        if !can_tools && !matches!(self.clis.tool_methods, Some(Ok(_))) {
            self.clis.tool_methods = Some(Ok(Vec::new()));
        }
        let need_cli = !matches!(self.clis.cli_methods, Some(Ok(_)));
        let need_tools = can_tools && !matches!(self.clis.tool_methods, Some(Ok(_)));
        if self.clis.methods_loading || (!need_cli && !need_tools) {
            return;
        }
        self.clis.methods_loading = true;
        self.services.call(
            move |c| async move {
                let cli = async {
                    match need_cli {
                        true => Some(c.detect_cli_install_methods().await),
                        false => None,
                    }
                };
                let tools = async {
                    match need_tools {
                        true => {
                            // server-compat: gated on tool_install
                            Some(c.detect_tool_install_methods().await)
                        }
                        false => None,
                    }
                };
                Ok(tokio::join!(cli, tools))
            },
            move |this: &mut Self, result, cx| {
                this.clis.methods_loading = false;
                match result {
                    Ok((cli, tools)) => {
                        if let Some(cli) = cli {
                            this.clis.cli_methods = Some(cli.map_err(UiError::from));
                        }
                        if let Some(tools) = tools {
                            this.clis.tool_methods = Some(tools.map_err(UiError::from));
                        }
                    }
                    Err(e) => {
                        if need_cli {
                            this.clis.cli_methods = Some(Err(e.clone()));
                        }
                        if need_tools {
                            this.clis.tool_methods = Some(Err(e));
                        }
                    }
                }
                cx.notify();
            },
            cx,
        );
    }

    fn configured_user(&self, cx: &App) -> Option<Option<String>> {
        self.bootstrap.read(cx).last().map(|b| match &b.config {
            ConfigSummary::Ready { user, .. } if !user.is_empty() => Some(user.clone()),
            _ => None,
        })
    }

    fn prefill(&mut self, cx: &mut Context<Self>) {
        let Some(configured) = self.configured_user(cx) else {
            return;
        };
        let Some(user) = configured.or_else(|| self.login.clone()) else {
            return;
        };
        if self.prefilled || user.is_empty() {
            return;
        }
        self.prefilled = true;
        if value(&self.name, cx).is_empty() {
            self.pending.push((self.name.clone(), user));
        }
        cx.notify();
    }

    pub(super) fn skipped_vec(&self) -> Vec<SetupStep> {
        self.skipped.iter().copied().collect()
    }

    pub(super) fn can_continue(&self, cx: &App) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        if self.unsupported || self.cli_updating {
            return false;
        }
        match self.step {
            SetupStep::Clis => setup::clis_can_next(
                status,
                self.clis.installing() || self.clis.resolving || self.clis.replacing_edited,
                self.clis.linking,
            ),
            SetupStep::Lead => lead_can_next(
                self.lead.selected,
                status,
                self.lead.saving || self.lead.installing.is_some() || self.lead.signing_in,
                &self.server_features(cx),
            ),
            SetupStep::Thoughts => false,
        }
    }

    pub(super) fn source(&self, cx: &App) -> Option<ThoughtsSource> {
        let t = &self.thoughts;
        let trimmed = |i: &Entity<InputState>| value(i, cx).trim().to_string();
        let source = match t.mode? {
            Mode::Create => ThoughtsSource::Create {
                path: trimmed(&t.create),
            },
            Mode::Disk => ThoughtsSource::Disk {
                path: trimmed(&t.disk),
            },
            Mode::Clone => ThoughtsSource::Clone {
                url: trimmed(&t.url),
                location: Some(trimmed(&t.location)).filter(|l| !l.is_empty()),
            },
        };
        let ready = match &source {
            ThoughtsSource::Create { path } | ThoughtsSource::Disk { path } => !path.is_empty(),
            ThoughtsSource::Clone { url, .. } => !url.is_empty(),
        };
        ready.then_some(source)
    }

    pub(super) fn active_folder_path(&self, cx: &App) -> Option<String> {
        let t = &self.thoughts;
        let raw = match t.mode? {
            Mode::Create => value(&t.create, cx),
            Mode::Disk => value(&t.disk, cx),
            Mode::Clone => value(&t.location, cx),
        };
        let trimmed = raw.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    pub(super) fn can_submit_thoughts(&self, cx: &App) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        if matches!(status.thoughts, ThoughtsStatus::ConfigError { .. }) {
            return false;
        }
        !self.thoughts.busy
            && self.thoughts.folder_problem.is_none()
            && !self.thoughts.checking_path
            && self.source(cx).is_some()
            && !value(&self.name, cx).trim().is_empty()
    }

    fn typing(&self, window: &Window, cx: &App) -> (bool, bool) {
        let t = &self.thoughts;
        let field = [&self.name, &t.create, &t.disk, &t.url, &t.location]
            .into_iter()
            .any(|i| i.read(cx).focus_handle(cx).is_focused(window));
        let terminal = self
            .clis
            .terminal
            .as_ref()
            .is_some_and(|(_, v)| v.read(cx).focus_handle(cx).is_focused(window));
        (field, terminal)
    }

    fn go(&mut self, step: SetupStep, window: &mut Window, cx: &mut Context<Self>) {
        if step == self.step {
            return;
        }
        self.release_step(cx);
        self.step = step;
        match step {
            SetupStep::Clis => self.maybe_auto_link(cx),
            SetupStep::Lead => {
                let features = self.server_features(cx);
                if (!self.lead.picked_by_user
                    || self
                        .lead
                        .selected
                        .is_some_and(|h| !setup::server_supports_lead(h, &features)))
                    && let Some(status) = &self.status
                {
                    self.lead.selected = default_lead_selection(status, &features);
                }
            }
            SetupStep::Thoughts => self.enter_thoughts(cx),
        }
        let focus = self.focus.clone();
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    pub fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_continue(cx) {
            return;
        }
        match self.step {
            SetupStep::Clis => {
                if let Some(status) = &self.status
                    && !step_done(SetupStep::Clis, status)
                {
                    self.skipped.insert(SetupStep::Clis);
                }
                self.advance(window, cx);
            }
            SetupStep::Lead => self.save_lead_and_advance(window, cx),
            SetupStep::Thoughts => {}
        }
    }

    pub fn skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.step == SetupStep::Clis {
            return;
        }
        self.skipped.insert(self.step);
        self.advance(window, cx);
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let skipped = self.skipped_vec();
        let next = self
            .status
            .as_ref()
            .and_then(|status| next_step(self.start, self.step, &skipped, status));
        match next {
            Some(step) => self.go(step, window, cx),
            None => self.exit(cx),
        }
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.step.prev() {
            self.go(prev, window, cx);
        }
    }

    pub fn exit(&mut self, cx: &mut Context<Self>) {
        self.release_step(cx);
        cx.emit(Close);
    }

    fn release_step(&mut self, cx: &mut Context<Self>) {
        if let Some((_, view)) = self.clis.terminal.take() {
            view.update(cx, |v, cx| v.close(cx));
        }
        self.clis.terminal_cli_update = None;
        self.clis.apple_poll = None;
    }

    pub(super) fn toggle_agent(&mut self, kind: BinaryKind, cx: &mut Context<Self>) {
        if self.clis.installing() {
            return;
        }
        if let Some(pos) = self.clis.ticked.iter().position(|k| *k == kind) {
            self.clis.ticked.remove(pos);
        } else {
            self.clis.ticked.push(kind);
        }
        cx.notify();
    }

    pub(super) fn start_batch_install(
        &mut self,
        method: CliInstallMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(status) = &self.status else {
            return;
        };
        let cli_methods = self
            .clis
            .cli_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let tool_methods = self
            .clis
            .tool_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let can_tools = self.can_install_tools(cx);
        let queue = install_queue(
            method.id,
            status,
            &self.clis.ticked,
            cli_methods,
            tool_methods,
            can_tools,
        );
        if queue.is_empty() {
            return;
        }
        self.clis.failures.clear();
        self.clis.failed_method = None;
        self.clis.failed_self_update = false;
        self.clis.pending_cli_update = None;
        self.clis.terminal_cli_update = None;
        self.clis.active_manager = Some((method.id, method.label.clone()));
        if method.in_terminal {
            if queue.contains(&InstallItem::CliUpdate) {
                self.clis.terminal_cli_update =
                    status.cli.update.as_ref().map(|u| PendingCliUpdate {
                        method_id: Some(method.id),
                        manager: method.label.clone(),
                        target: u.version.clone(),
                        output: None,
                    });
            }
            let commands: Vec<String> = queue
                .iter()
                .filter_map(|item| {
                    let methods =
                        setup::methods_for(item.kind(), cli_methods, tool_methods, can_tools);
                    let m = methods.iter().find(|m| m.id == method.id)?;
                    Some(match item {
                        InstallItem::CliUpdate => setup::cli_update_command(m),
                        _ => m.command.clone(),
                    })
                })
                .collect();
            let joined = commands.join("; ");
            self.clis.queue = queue;
            self.clis.current = self.clis.queue.first().copied();
            self.clis.terminal_exited = false;
            let view = self.setup_terminal(SetupCommand::Shell(joined), window, cx);
            self.clis.terminal = Some((method.label, view));
            cx.notify();
            return;
        }
        self.clis.queue = queue;
        self.run_next_install(window, cx);
    }

    pub(super) fn start_single_install(
        &mut self,
        kind: BinaryKind,
        method: CliInstallMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let item = match kind {
            BinaryKind::Hyprlayer
                if self
                    .status
                    .as_ref()
                    .is_some_and(|s| s.cli.binary.state != BinaryState::Missing) =>
            {
                InstallItem::CliUpdate
            }
            BinaryKind::Hyprlayer => InstallItem::CliInstall,
            other => InstallItem::Tool(other),
        };
        self.clis.failures.retain(|f| f.kind != kind);
        self.clis.failed_self_update = false;
        if matches!(item, InstallItem::CliUpdate) {
            self.clis.pending_cli_update = None;
            self.clis.terminal_cli_update = None;
        }
        self.clis.active_manager = Some((method.id, method.label.clone()));
        if method.in_terminal {
            if matches!(item, InstallItem::CliUpdate) {
                self.clis.terminal_cli_update = self
                    .status
                    .as_ref()
                    .and_then(|s| s.cli.update.as_ref())
                    .map(|u| PendingCliUpdate {
                        method_id: Some(method.id),
                        manager: method.label.clone(),
                        target: u.version.clone(),
                        output: None,
                    });
            }
            let cmd = match item {
                InstallItem::CliUpdate => setup::cli_update_command(&method),
                _ => method.command.clone(),
            };
            self.clis.queue = vec![item];
            self.clis.current = Some(item);
            self.clis.terminal_exited = false;
            let view = self.setup_terminal(SetupCommand::Shell(cmd), window, cx);
            self.clis.terminal = Some((method.label, view));
            cx.notify();
            return;
        }
        self.clis.queue = vec![item];
        self.run_next_install(window, cx);
    }

    pub(super) fn start_cli_self_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clis
            .failures
            .retain(|f| f.kind != BinaryKind::Hyprlayer);
        self.clis.failed_method = None;
        self.clis.failed_self_update = false;
        self.clis.pending_cli_update = None;
        self.clis.terminal_cli_update = None;
        self.clis.active_manager = None;
        self.clis.queue = vec![InstallItem::CliUpdate];
        self.run_next_install(window, cx);
    }

    pub(super) fn retry_failed_installs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clis.failed_self_update {
            self.start_cli_self_update(window, cx);
            return;
        }
        let Some(method_id) = self.clis.failed_method else {
            return;
        };
        let cli_methods = self
            .clis
            .cli_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let tool_methods = self
            .clis
            .tool_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let can_tools = self.can_install_tools(cx);
        if let Some(status) = &self.status
            && install_queue(
                method_id,
                status,
                &self.clis.ticked,
                &cli_methods,
                &tool_methods,
                can_tools,
            )
            .is_empty()
        {
            self.clis.failures.clear();
            self.clis.failed_method = None;
            cx.notify();
            return;
        }
        let method = cli_methods
            .into_iter()
            .chain(tool_methods.into_iter().flat_map(|t| t.methods))
            .find(|m| m.id == method_id && m.available);
        if let Some(method) = method {
            self.start_batch_install(method, window, cx);
        }
    }

    fn run_next_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clis.queue.is_empty() {
            self.clis.current = None;
            let had_failure = !self.clis.failures.is_empty();
            if had_failure {
                match self.clis.active_manager.as_ref() {
                    Some((id, _)) => self.clis.failed_method = Some(*id),
                    None => self.clis.failed_self_update = true,
                }
            }
            self.clis.active_manager = None;
            self.bootstrap.update(cx, |q, cx| q.invalidate(cx));
            self.refresh_status(window, cx);
            cx.notify();
            return;
        }
        let item = self.clis.queue.remove(0);
        self.clis.current = Some(item);
        let weak_window = window.window_handle();
        match item {
            InstallItem::CliInstall => {
                let Some((method_id, label)) = self.clis.active_manager.clone() else {
                    self.clis.current = None;
                    return;
                };
                self.services.call(
                    move |c| async move { c.install_hyprlayer_cli(method_id).await },
                    move |this: &mut Self, result, cx| {
                        this.finish_install_item(
                            item,
                            label,
                            result.map_err(|e| (e.message, e.remedy)),
                            weak_window,
                            cx,
                        );
                    },
                    cx,
                );
            }
            InstallItem::CliUpdate => {
                let (method_id, label) = self
                    .clis
                    .active_manager
                    .clone()
                    .map(|(id, l)| (Some(id), l))
                    .unwrap_or_else(|| (None, "Hyprlayer".into()));
                let target = self
                    .status
                    .as_ref()
                    .and_then(|s| s.cli.update.as_ref())
                    .map(|u| u.version.clone());
                self.services.call(
                    |c| async move { c.update_hyprlayer_cli().await },
                    move |this: &mut Self, result, cx| {
                        let mapped = match result {
                            Ok(r) if r.ok => {
                                this.clis.pending_cli_update =
                                    target.map(|target| PendingCliUpdate {
                                        method_id,
                                        manager: label.clone(),
                                        target,
                                        output: combined_output(&r.stdout, &r.stderr),
                                    });
                                Ok(())
                            }
                            Ok(r) => {
                                let out = combined_output(&r.stdout, &r.stderr);
                                Err(("The update didn't finish.".into(), out))
                            }
                            Err(e) => Err((e.message, e.remedy)),
                        };
                        this.finish_install_item(item, label, mapped, weak_window, cx);
                    },
                    cx,
                );
            }
            InstallItem::Tool(kind) => {
                let Some((method_id, label)) = self.clis.active_manager.clone() else {
                    self.clis.current = None;
                    return;
                };
                let can_tools = self.can_install_tools(cx);
                if !can_tools {
                    self.finish_install_item(
                        item,
                        label,
                        Err(("Server does not support tool installs.".into(), None)),
                        weak_window,
                        cx,
                    );
                    return;
                }
                self.services.call(
                    move |c| async move {
                        // server-compat: gated on tool_install
                        c.install_tool(kind, method_id).await
                    },
                    move |this: &mut Self, result, cx| {
                        if method_id == CliInstallMethodId::AppleTools
                            && kind == BinaryKind::Git
                            && matches!(&result, Ok(b) if b.state == BinaryState::Missing)
                        {
                            this.start_apple_tools_poll(weak_window, cx);
                            return;
                        }
                        let mapped = match result {
                            Ok(b) if b.state != BinaryState::Missing => Ok(()),
                            Ok(_) => Err((
                                format!(
                                    "{} wasn't found after installing.",
                                    setup::tool_name(kind)
                                ),
                                None,
                            )),
                            Err(e) => Err((e.message, e.remedy)),
                        };
                        this.finish_install_item(item, label, mapped, weak_window, cx);
                    },
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn finish_install_item(
        &mut self,
        item: InstallItem,
        manager: String,
        result: Result<(), (String, Option<String>)>,
        window: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        if let Err((message, output)) = result {
            self.clis.failures.push(InstallFailure {
                kind: item.kind(),
                is_update: matches!(item, InstallItem::CliUpdate),
                manager,
                message,
                output,
                show_output: false,
            });
        } else {
            self.clis.ticked.retain(|k| *k != item.kind());
            self.bootstrap.update(cx, |q, cx| q.invalidate(cx));
        }
        let _ = window.update(cx, |_, window, cx| {
            let _ = self;
            let _ = (window, cx);
        });
        let entity = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let _ = window.update(cx, |_, window, cx| {
                if let Some(entity) = entity.upgrade() {
                    entity.update(cx, |this, cx| {
                        this.refresh_status(window, cx);
                        this.run_next_install(window, cx);
                    });
                }
            });
        })
        .detach();
    }

    pub(super) fn cancel_apple_tools_wait(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clis.apple_poll = None;
        self.clis.current = None;
        self.clis.queue.clear();
        self.clis.active_manager = None;
        self.refresh_status(window, cx);
        cx.notify();
    }

    fn start_apple_tools_poll(&mut self, window: gpui::AnyWindowHandle, cx: &mut Context<Self>) {
        let connection = self.services.connection.clone();
        let io = self.services.io.clone();
        self.clis.apple_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let client = cx.update(|cx| connection.read(cx).client());
                let Some(client) = client else {
                    continue;
                };
                let found = io
                    .handle()
                    .spawn(async move {
                        let bins = client.redetect_binaries().await.ok()?;
                        Some(
                            bins.iter()
                                .any(|b| b.kind == BinaryKind::Git && b.state == BinaryState::Ok),
                        )
                    })
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or(false);
                if found {
                    let _ = window.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.clis.apple_poll = None;
                            this.clis.current = None;
                            this.run_next_install(window, cx);
                        });
                    });
                    break;
                }
            }
        }));
    }

    fn setup_terminal(
        &mut self,
        command: SetupCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        let (connection, io) = (self.services.connection.clone(), self.services.io.clone());
        let view = cx.new(|cx| {
            TerminalView::new(Kind::Setup(command), None, None, connection, io, window, cx)
        });
        let weak_window = window.window_handle();
        cx.observe(&view, move |this, view, cx| {
            if this.clis.terminal_exited || this.clis.terminal.is_none() {
                return;
            }
            let exited = view.read(cx).exited().is_some();
            let err = view.read(cx).error().map(str::to_string);
            if !exited && err.is_none() {
                return;
            }
            this.clis.terminal_exited = true;
            let current = this.clis.current.take();
            let queued = std::mem::take(&mut this.clis.queue);
            let manager = this.clis.active_manager.take();
            if let Some(err) = err {
                this.clis.terminal_cli_update = None;
                let item = current.or_else(|| queued.into_iter().next());
                if let Some((method_id, label)) = manager {
                    this.clis.failed_method = Some(method_id);
                    if let Some(item) = item {
                        this.clis.failures.push(InstallFailure {
                            kind: item.kind(),
                            is_update: matches!(item, InstallItem::CliUpdate),
                            manager: label,
                            message: err,
                            output: None,
                            show_output: false,
                        });
                    }
                }
                if let Some((_, view)) = this.clis.terminal.take() {
                    view.update(cx, |v, cx| v.close(cx));
                }
                cx.notify();
            } else {
                if let Some(pending) = this.clis.terminal_cli_update.take() {
                    this.clis.pending_cli_update = Some(pending);
                }
                this.redetect_and_refresh(weak_window, cx);
            }
        })
        .detach();
        let focus = view.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        view
    }

    fn redetect_and_refresh(&mut self, window: gpui::AnyWindowHandle, cx: &mut Context<Self>) {
        self.services.call(
            |c| async move { c.redetect_binaries().await },
            move |this: &mut Self, _, cx| {
                this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                let entity = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        if let Some(entity) = entity.upgrade() {
                            entity.update(cx, |this, cx| this.refresh_status(window, cx));
                        }
                    });
                })
                .detach();
            },
            cx,
        );
    }

    pub fn redetect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.redetect_and_refresh(window.window_handle(), cx);
    }

    pub(super) fn maybe_auto_link(&mut self, cx: &mut Context<Self>) {
        let Some(status) = &self.status else {
            return;
        };
        if !cli_ready_for_linking(status)
            || status.agents_error.is_some()
            || !edited_agent_paths(status).is_empty()
            || all_agents_linked(status)
            || has_unsettled_conflicts(status)
            || self.clis.installing()
            || self.clis.linking
            || self.clis.auto_linked
        {
            return;
        }
        self.clis.auto_linked = true;
        self.clis.linking = true;
        self.clis.link_error = None;
        self.services.call(
            |c| async move { c.update_agent_bundle().await },
            |this: &mut Self, result, cx| {
                this.clis.linking = false;
                match result {
                    Ok(_) => {
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) if e.code == "cli_updating" => {
                        this.cli_updating = true;
                        this.clis.auto_linked = false;
                    }
                    Err(e) if e.code == "agent_files_edited" => {
                        this.record_edited_paths(&e, &[]);
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) if e.code == "agent_files_unchecked" => {
                        this.clis.unchecked_error = Some(e);
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) => {
                        this.refresh_status_after_link(
                            Some(LinkFailure {
                                message: "Hyprlayer couldn't link your agents.".into(),
                                detail: Some(e.message),
                                output: e.remedy,
                                show_output: false,
                            }),
                            cx,
                        );
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn retry_link(&mut self, cx: &mut Context<Self>) {
        if self.clis.linking {
            return;
        }
        self.clis.linking = true;
        self.clis.link_error = None;
        self.clis.unchecked_error = None;
        self.clis.resolve_error = None;
        self.clis.resolve_needs_reinstall = false;
        self.services.call(
            |c| async move { c.repair_agent_bundle().await },
            |this: &mut Self, result, cx| {
                this.clis.linking = false;
                match result {
                    Ok(install) if install.ok => {
                        this.refresh_status_after_link(None, cx);
                    }
                    Ok(install) if !install.conflicts.is_empty() => {
                        this.refresh_status_after_link(None, cx);
                    }
                    Ok(install) => {
                        let output = combined_output(&install.stdout, &install.stderr);
                        this.refresh_status_after_link(
                            Some(LinkFailure {
                                message: "Hyprlayer couldn't link your agents.".into(),
                                detail: None,
                                output,
                                show_output: false,
                            }),
                            cx,
                        );
                    }
                    Err(e) if e.code == "cli_updating" => {
                        this.cli_updating = true;
                    }
                    Err(e) if e.code == "agent_files_edited" => {
                        this.record_edited_paths(&e, &[]);
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) if e.code == "agent_files_unchecked" => {
                        this.clis.unchecked_error = Some(e);
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) => {
                        this.refresh_status_after_link(
                            Some(LinkFailure {
                                message: "Hyprlayer couldn't link your agents.".into(),
                                detail: Some(e.message),
                                output: e.remedy,
                                show_output: false,
                            }),
                            cx,
                        );
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn confirm_reinstall_agents_anyway(&mut self, cx: &mut Context<Self>) {
        if self.clis.linking {
            return;
        }
        self.clis.linking = true;
        self.clis.link_error = None;
        self.clis.unchecked_error = None;
        self.clis.resolve_error = None;
        self.clis.resolve_needs_reinstall = false;
        self.services.call(
            |c| async move {
                // server-compat: gated on setup_status
                c.reinstall_agents_anyway().await
            },
            |this: &mut Self, result, cx| {
                this.clis.linking = false;
                match result {
                    Ok(install) if install.ok || !install.conflicts.is_empty() => {
                        this.refresh_status_after_link(None, cx);
                    }
                    Ok(install) => {
                        let output = combined_output(&install.stdout, &install.stderr);
                        this.refresh_status_after_link(
                            Some(LinkFailure {
                                message: "Hyprlayer couldn't link your agents.".into(),
                                detail: None,
                                output,
                                show_output: false,
                            }),
                            cx,
                        );
                    }
                    Err(e) if e.code == "cli_updating" => {
                        this.cli_updating = true;
                    }
                    Err(e) if e.code == "agent_files_edited" => {
                        this.record_edited_paths(&e, &[]);
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) => {
                        this.refresh_status_after_link(
                            Some(LinkFailure {
                                message: "Hyprlayer couldn't link your agents.".into(),
                                detail: Some(e.message),
                                output: e.remedy,
                                show_output: false,
                            }),
                            cx,
                        );
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn record_edited_paths(&mut self, err: &UiError, seen: &[String]) {
        let mut paths = parse_edited_from_message(&err.message);
        if paths.is_empty() {
            paths = self
                .status
                .as_ref()
                .map(edited_agent_paths)
                .unwrap_or_default();
        } else {
            paths.extend(seen.iter().cloned());
            paths.sort();
            paths.dedup();
        }
        self.clis.edited_paths = paths;
    }

    pub(super) fn confirm_replace_edited(&mut self, cx: &mut Context<Self>) {
        if self.clis.replacing_edited || self.clis.edited_paths.is_empty() {
            return;
        }
        let seen = self.clis.edited_paths.clone();
        let seen_for_err = seen.clone();
        self.clis.replacing_edited = true;
        self.clis.edited_changed = false;
        self.clis.resolve_error = None;
        self.clis.resolve_needs_reinstall = false;
        self.services.call(
            move |c| async move {
                // server-compat: gated on setup_status
                c.replace_edited_agents(seen).await
            },
            move |this: &mut Self, result, cx| {
                this.clis.replacing_edited = false;
                match result {
                    Ok(install) if install.ok || !install.conflicts.is_empty() => {
                        this.clis.edited_paths.clear();
                        this.clis.edited_changed = false;
                        this.refresh_status_after_link(None, cx);
                    }
                    Ok(install) => {
                        let output = combined_output(&install.stdout, &install.stderr);
                        this.refresh_status_after_link(
                            Some(LinkFailure {
                                message: "Hyprlayer couldn't link your agents.".into(),
                                detail: None,
                                output,
                                show_output: false,
                            }),
                            cx,
                        );
                    }
                    Err(e) if e.code == "cli_updating" => {
                        this.cli_updating = true;
                    }
                    Err(e) if e.code == "agent_files_edited" => {
                        this.clis.edited_changed = true;
                        this.record_edited_paths(&e, &seen_for_err);
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) if e.code == "agent_files_unchecked" => {
                        this.clis.unchecked_error = Some(e);
                    }
                    Err(e) => {
                        this.clis.resolve_error = Some(e);
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn refresh_status_after_link(
        &mut self,
        pending_error: Option<LinkFailure>,
        cx: &mut Context<Self>,
    ) {
        if self.supports_setup_status(cx) != Some(true) {
            return;
        }
        self.status_seq += 1;
        let seq = self.status_seq;
        self.services.call(
            |c| async move {
                // server-compat: gated on setup_status
                c.get_setup_status().await
            },
            move |this: &mut Self, result, cx| {
                if this.status_seq != seq {
                    return;
                }
                match result {
                    Ok(status) => {
                        this.cli_updating = false;
                        this.prune_resolved_failures(&status);
                        this.note_cli_version(&status);
                        for conflict in unsettled_conflicts(&status) {
                            this.clis
                                .conflict_choices
                                .entry(conflict.path.clone())
                                .or_insert_with(|| default_conflict_action(&conflict));
                        }
                        let edited = edited_agent_paths(&status);
                        if !edited.is_empty() {
                            this.clis.edited_paths = edited;
                            this.clis.link_error = None;
                        } else if status.agents_error.is_none() {
                            this.clis.edited_paths.clear();
                            this.clis.edited_changed = false;
                        }
                        if has_unsettled_conflicts(&status) || all_agents_linked(&status) {
                            this.clis.link_error = None;
                        } else if let Some(err) = pending_error {
                            this.clis.link_error = Some(err);
                        }
                        this.status = Some(status);
                    }
                    Err(e) if e.code == "cli_updating" => {
                        this.cli_updating = true;
                    }
                    Err(_) => {
                        if let Some(err) = pending_error {
                            this.clis.link_error = Some(err);
                        }
                    }
                }
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn set_conflict_action(
        &mut self,
        path: String,
        action: ConflictAction,
        cx: &mut Context<Self>,
    ) {
        self.clis.conflict_choices.insert(path, action);
        cx.notify();
    }

    pub(super) fn toggle_conflict_backup(&mut self, cx: &mut Context<Self>) {
        self.clis.backup_before_replace = !self.clis.backup_before_replace;
        cx.notify();
    }

    pub(super) fn apply_conflicts(&mut self, cx: &mut Context<Self>) {
        let Some(status) = &self.status else {
            return;
        };
        if self.clis.resolving || !status.cli.binary.is_at_least(SETUP_CLI) {
            return;
        }
        let conflicts = unsettled_conflicts(status);
        if conflicts.is_empty() {
            return;
        }
        let mut replace = Vec::new();
        let mut keep = Vec::new();
        for conflict in &conflicts {
            let action = self
                .clis
                .conflict_choices
                .get(&conflict.path)
                .copied()
                .unwrap_or_else(|| default_conflict_action(conflict));
            match action {
                ConflictAction::Replace => replace.push(conflict.path.clone()),
                ConflictAction::Keep => keep.push(conflict.path.clone()),
            }
        }
        let backup = self.clis.backup_before_replace && !replace.is_empty();
        self.clis.resolving = true;
        self.clis.resolve_error = None;
        self.clis.resolve_needs_reinstall = false;
        self.services.call(
            move |c| async move {
                // server-compat: gated on setup_status
                c.resolve_agent_conflicts(replace, keep, backup).await
            },
            |this: &mut Self, result, cx| {
                this.clis.resolving = false;
                match result {
                    Ok(resolution) => {
                        let backups: Vec<&str> = resolution
                            .replaced
                            .iter()
                            .filter_map(|r| r.backup.as_deref())
                            .collect();
                        if let Some(first) = backups.first() {
                            let first_path = PathBuf::from(first);
                            let name = first_path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| (*first).to_string());
                            let folder =
                                first_path.parent().map(PathBuf::from).unwrap_or(first_path);
                            this.clis.backup_notice = Some(BackupNotice {
                                count: backups.len(),
                                first_name: name,
                                folder,
                            });
                        }
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) if e.code == "cli_updating" => {
                        this.cli_updating = true;
                    }
                    Err(e) if e.code == "agent_files_edited" => {
                        this.record_edited_paths(&e, &[]);
                        this.clis.resolve_error = Some(e);
                    }
                    Err(e) if e.code == "agent_files_unchecked" => {
                        this.clis.unchecked_error = Some(e);
                    }
                    Err(e) if e.code == "agent_files_need_reinstall" => {
                        this.clis.resolve_needs_reinstall = true;
                        this.clis.resolve_error = Some(e);
                    }
                    Err(e) => {
                        this.clis.resolve_error = Some(e);
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn locate_tool(
        &mut self,
        kind: BinaryKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let me = cx.entity().downgrade();
        let on_pick = Rc::new(move |picked: String, _: &mut Window, cx: &mut App| {
            let _ = me.update(cx, |this, cx| this.set_override(kind, picked, cx));
        });
        path::browse_file(locate_title(kind), None, &self.nav, on_pick, window, cx);
    }

    pub fn set_override(&mut self, kind: BinaryKind, path: String, cx: &mut Context<Self>) {
        self.clis.locating = Some(kind);
        self.clis.locate_error = None;
        self.services.call(
            move |c| async move { c.set_binary_override(kind, Some(path)).await },
            |this: &mut Self, result, cx| {
                this.clis.locating = None;
                match result {
                    Ok(_) => {
                        this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                        this.refresh_status_after_link(None, cx);
                    }
                    Err(e) => this.clis.locate_error = Some(e.message),
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn copy_command(
        &mut self,
        kind: BinaryKind,
        method_id: CliInstallMethodId,
        command: String,
        cx: &mut Context<Self>,
    ) {
        crate::effects::run(crate::effects::Effect::Copy { text: command }, cx);
        let key = (kind, method_id);
        self.clis.copied = Some(key);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.clis.copied == Some(key) {
                    this.clis.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn select_lead(&mut self, harness: Harness, cx: &mut Context<Self>) {
        self.lead.selected = Some(harness);
        self.lead.picked_by_user = true;
        self.lead.save_error = None;
        self.lead.install_error = None;
        cx.notify();
    }

    fn cycle_lead(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(status) = &self.status else {
            return;
        };
        let available: Vec<Harness> = setup::supported_lead_harnesses(&self.server_features(cx))
            .into_iter()
            .filter(|h| {
                status
                    .agents
                    .iter()
                    .any(|a| a.harness == *h && a.binary.state != BinaryState::Missing)
            })
            .collect();
        if available.len() < 2 {
            return;
        }
        let step = if back { available.len() - 1 } else { 1 };
        let next = match self.lead.selected {
            Some(current) => available
                .iter()
                .position(|h| *h == current)
                .map(|i| available[(i + step) % available.len()])
                .unwrap_or(available[0]),
            None => available[0],
        };
        self.select_lead(next, cx);
    }

    pub(super) fn start_lead_sign_in(
        &mut self,
        harness: Harness,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.lead.signing_in = true;
        let entity = cx.entity().downgrade();
        let weak_window = window.window_handle();
        let connection = self.services.connection.clone();
        let target = connection.read(cx).target().name();
        let step = crate::features::lead::harness::lead_sign_in_step(
            harness,
            connection.read(cx).server_features().as_ref(),
        );
        let io = self.services.io.clone();
        crate::features::settings::open_lead_login(
            harness,
            &connection,
            &io,
            move |cx| {
                let signed = match step {
                    crate::features::lead::harness::LeadSignInStep::InAppFlow => {
                        Some(crate::navigation::SignedIn::LeadCodex(target.clone()))
                    }
                    crate::features::lead::harness::LeadSignInStep::TerminalCommand(_) => {
                        Some(crate::navigation::SignedIn::Harness(
                            crate::navigation::HarnessTab::from(harness),
                        ))
                    }
                    crate::features::lead::harness::LeadSignInStep::HarnessSettings => None,
                };
                if let Some(signed) = signed {
                    cx.update_default_global::<crate::navigation::SignIns, _>(|s, _| {
                        s.latest = Some(signed);
                    });
                }
                let _ = weak_window.update(cx, |_, window, cx| {
                    if let Some(entity) = entity.upgrade() {
                        entity.update(cx, |this, cx| {
                            this.lead.signing_in = false;
                            this.refresh_status(window, cx);
                            cx.notify();
                        });
                    }
                });
            },
            window,
            cx,
        );
        cx.notify();
    }

    pub(super) fn cancel_lead_sign_in(&mut self, cx: &mut Context<Self>) {
        self.lead.signing_in = false;
        cx.notify();
    }

    pub(super) fn install_lead_provider(
        &mut self,
        harness: Harness,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = harness_kind(harness);
        let cli_methods = self
            .clis
            .cli_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let tool_methods = self
            .clis
            .tool_methods
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let Some(method) =
            first_available_method(kind, cli_methods, tool_methods, self.can_install_tools(cx))
        else {
            crate::effects::open_link(setup::tool_link(kind).url.into(), cx);
            return;
        };
        if method.in_terminal {
            self.step = SetupStep::Clis;
            self.start_single_install(kind, method, window, cx);
            return;
        }
        self.lead.installing = Some(harness);
        self.lead.install_error = None;
        let weak_window = window.window_handle();
        let method_id = method.id;
        self.services.call(
            move |c| async move {
                // server-compat: gated on tool_install
                c.install_tool(kind, method_id).await
            },
            move |this: &mut Self, result, cx| {
                this.lead.installing = None;
                match result {
                    Ok(b) if b.state != BinaryState::Missing => {
                        this.lead.selected = Some(harness);
                        this.lead.picked_by_user = true;
                        this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                        let entity = cx.entity().downgrade();
                        cx.spawn(async move |_, cx| {
                            let _ = weak_window.update(cx, |_, window, cx| {
                                if let Some(entity) = entity.upgrade() {
                                    entity.update(cx, |this, cx| this.refresh_status(window, cx));
                                }
                            });
                        })
                        .detach();
                    }
                    Ok(_) => {
                        this.lead.install_error = Some((
                            harness,
                            format!("{} wasn't found after installing.", setup::tool_name(kind)),
                        ));
                    }
                    Err(e) => {
                        this.lead.install_error = Some((harness, e.message));
                    }
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn save_lead_and_advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(harness) = self.lead.selected else {
            return;
        };
        if self.lead.saving {
            return;
        }
        let Some(mut settings) = self.services.app_settings(cx) else {
            return;
        };
        settings
            .agent_control
            .lead
            .get_or_insert_with(Default::default)
            .harness = Some(harness);
        self.lead.saving = true;
        self.lead.save_error = None;
        let weak_window = window.window_handle();
        self.services.call(
            move |c| async move { c.set_app_settings(settings).await },
            move |this: &mut Self, result, cx| {
                this.lead.saving = false;
                match result {
                    Ok(_) => {
                        this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                        if let Some(status) = this.status.as_mut() {
                            status.lead.harness = Some(harness);
                            status.lead.chosen = true;
                            status.lead.needs = None;
                        }
                        let entity = cx.entity().downgrade();
                        cx.spawn(async move |_, cx| {
                            let _ = weak_window.update(cx, |_, window, cx| {
                                if let Some(entity) = entity.upgrade() {
                                    entity.update(cx, |this, cx| this.advance(window, cx));
                                }
                            });
                        })
                        .detach();
                    }
                    Err(e) => this.lead.save_error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn enter_thoughts(&mut self, cx: &mut Context<Self>) {
        self.folder_seq += 1;
        self.thoughts.checking_path = false;
        self.thoughts.error = None;
        let Some(folder) = self.thoughts.folder.clone() else {
            return;
        };
        let field = match folder.mode {
            Mode::Disk => self.thoughts.disk.clone(),
            _ => self.thoughts.create.clone(),
        };
        self.pending
            .push((field, folder.path.clone().unwrap_or_default()));
        self.thoughts.mode = Some(folder.mode);
        self.thoughts.checked_path = folder.path;
        self.show_folder_check(folder.problem);
        cx.notify();
    }

    fn show_folder_check(&mut self, result: Result<Option<FolderProblem>, UiError>) {
        match result {
            Ok(problem) => {
                self.thoughts.folder_problem = problem;
                self.thoughts
                    .error
                    .take_if(|e| e.code == "folder_check_failed");
            }
            Err(e) => {
                self.thoughts.error = Some(UiError {
                    code: "folder_check_failed".into(),
                    message: e.message,
                    remedy: e.remedy,
                });
            }
        }
    }

    pub(super) fn default_location(&self) -> String {
        match &self.thoughts.probe {
            Some(Ok(p)) => p.default_path.clone(),
            _ => "~/thoughts".into(),
        }
    }

    pub(super) fn apply_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (field, v) in std::mem::take(&mut self.pending) {
            field.update(cx, |f, cx| f.set_value(v, window, cx));
        }
    }

    pub fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.thoughts.mode.is_none_or(|current| current == mode) {
            return;
        }
        let default = self.default_location();
        let t = &self.thoughts;
        let fields: Vec<(Entity<InputState>, String)> = match mode {
            Mode::Clone => vec![
                (t.url.clone(), String::new()),
                (t.location.clone(), default.clone()),
            ],
            Mode::Disk => vec![(t.disk.clone(), String::new())],
            Mode::Create => vec![(t.create.clone(), default.clone())],
        };
        for (field, v) in fields {
            field.update(cx, |f, cx| f.set_value(v, window, cx));
        }
        self.thoughts.mode = Some(mode);
        self.thoughts.folder_problem = None;
        self.thoughts.checked_path = None;
        self.check_active_folder(cx);
        cx.notify();
    }

    fn cycle_thoughts_mode(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.thoughts.busy {
            return;
        }
        let modes = [Mode::Create, Mode::Clone, Mode::Disk];
        let next = match self.thoughts.mode {
            Some(current) => {
                let i = modes.iter().position(|m| *m == current).unwrap_or(0);
                let step = if back { modes.len() - 1 } else { 1 };
                modes[(i + step) % modes.len()]
            }
            None => Mode::Create,
        };
        self.set_mode(next, window, cx);
    }

    pub(super) fn use_default_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default = self.default_location();
        let field = match self.thoughts.mode {
            Some(Mode::Create) => self.thoughts.create.clone(),
            Some(Mode::Disk) => self.thoughts.disk.clone(),
            Some(Mode::Clone) => self.thoughts.location.clone(),
            None => return,
        };
        field.update(cx, |f, cx| f.set_value(default.clone(), window, cx));
        self.check_folder_path(default, cx);
        cx.notify();
    }

    pub(super) fn check_active_folder(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.active_folder_path(cx) {
            self.check_folder_path(path, cx);
        } else {
            self.thoughts.folder_problem = None;
            self.thoughts.checked_path = None;
            self.thoughts.checking_path = false;
        }
    }

    pub(super) fn check_folder_path(&mut self, path: String, cx: &mut Context<Self>) {
        if self.supports_setup_status(cx) != Some(true) {
            return;
        }
        self.folder_seq += 1;
        let seq = self.folder_seq;
        self.thoughts.checking_path = true;
        let queried = path.clone();
        self.services.call(
            move |c| async move {
                // server-compat: gated on setup_status
                c.check_thoughts_location(path).await
            },
            move |this: &mut Self, result, cx| {
                if this.folder_seq != seq {
                    return;
                }
                this.thoughts.checking_path = false;
                this.thoughts.checked_path = Some(queried);
                this.show_folder_check(result);
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn browse(
        &mut self,
        field: Entity<InputState>,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = browse_start(&value(&field, cx));
        let on_pick = Rc::new(move |picked: String, window: &mut Window, cx: &mut App| {
            path::pick(&field, picked, window, cx);
        });
        path::browse_folder(title, start, &self.nav, on_pick, window, cx);
    }

    pub fn set_up(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source(cx).filter(|_| self.can_submit_thoughts(cx)) else {
            return;
        };
        let user = value(&self.name, cx).trim().to_string();
        self.thoughts.busy = true;
        self.thoughts.error = None;
        self.services.call(
            move |c| async move { c.init_thoughts_repo(user, source).await },
            |this: &mut Self, result, cx| {
                this.thoughts.busy = false;
                match result {
                    Ok(_) => {
                        this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                        this.exit(cx);
                    }
                    Err(e) => this.thoughts.error = Some(e),
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn thoughts_ready(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| step_done(SetupStep::Thoughts, s))
    }

    pub fn dump(&self, cx: &App) -> Value {
        let config = match self.bootstrap.read(cx).last().map(|b| &b.config) {
            Some(ConfigSummary::Missing { .. }) => "missing",
            Some(ConfigSummary::Ready { .. }) => "ready",
            Some(ConfigSummary::Error { .. }) => "error",
            None => "loading",
        };
        let step_state = match self.step {
            SetupStep::Clis => json!({
                "loading": self.status.is_none() && !self.unsupported,
                "cliUpdating": self.cli_updating,
                "cli": self.status.as_ref().map(|s| json!({
                    "state": format!("{:?}", s.cli.binary.state),
                    "version": s.cli.binary.version,
                    "update": s.cli.update,
                })),
                "git": self.status.as_ref().map(|s| json!({
                    "state": format!("{:?}", s.git.binary.state),
                    "version": s.git.binary.version,
                })),
                "agents": self.status.as_ref().map(|s| s.agents.iter().map(|a| json!({
                    "harness": a.harness.as_str(),
                    "installed": a.binary.state == BinaryState::Ok,
                    "version": a.binary.version,
                    "linked": a.linked,
                    "conflicts": a.conflicts.iter().filter(|c| !c.kept).count(),
                })).collect::<Vec<_>>()),
                "ticked": self.clis.ticked.iter().map(|k| k.command_name()).collect::<Vec<_>>(),
                "installing": self.clis.installing(),
                "linking": self.clis.linking,
                "failures": self.clis.failures.iter().map(|f| json!({
                    "kind": f.kind.command_name(),
                    "isUpdate": f.is_update,
                    "message": f.message,
                })).collect::<Vec<_>>(),
                "agentsError": self.status.as_ref().and_then(|s| s.agents_error.as_deref()),
                "uncheckedError": self.clis.unchecked_error.as_ref().map(|e| &e.message),
                "linkError": self.clis.link_error.as_ref().map(|e| &e.message),
                "editedPaths": self.clis.edited_paths,
                "editedChanged": self.clis.edited_changed,
                "appleWaiting": self.clis.apple_poll.is_some(),
                "methodsError": self
                    .clis
                    .cli_methods
                    .as_ref()
                    .and_then(|r| r.as_ref().err())
                    .or_else(|| self.clis.tool_methods.as_ref().and_then(|r| r.as_ref().err()))
                    .map(|e| &e.message),
                "conflicts": self.status.as_ref().map(|s| unsettled_conflicts(s).into_iter().map(|c| json!({
                    "path": c.path,
                    "kind": c.kind,
                    "choice": match self.clis.conflict_choices.get(&c.path).copied().unwrap_or_else(|| default_conflict_action(&c)) {
                        ConflictAction::Replace => "replace",
                        ConflictAction::Keep => "keep",
                    },
                })).collect::<Vec<_>>()),
                "backupBeforeReplace": self.clis.backup_before_replace,
                "backupNotice": self.clis.backup_notice.as_ref().map(|b| json!({
                    "count": b.count,
                    "name": b.first_name,
                })),
                "locateError": self.clis.locate_error,
                "terminal": self.clis.terminal.as_ref().map(|(label, v)| json!({
                    "method": label,
                    "view": v.read(cx).dump(),
                })),
                "terminalExited": self.clis.terminal_exited,
                "methods": (!self.clis.methods_loading)
                    .then(|| self.clis.cli_methods.as_ref().and_then(|r| r.as_ref().ok()))
                    .flatten()
                    .map(|m| {
                        m.iter()
                            .map(|m| {
                                json!({
                                    "id": format!("{:?}", m.id).to_lowercase(),
                                    "available": m.available,
                                    "inTerminal": m.in_terminal,
                                })
                            })
                            .collect::<Vec<_>>()
                    }),
            }),
            SetupStep::Lead => json!({
                "selected": self.lead.selected.map(|h| h.as_str()),
                "installing": self.lead.installing.map(|h| h.as_str()),
                "saving": self.lead.saving,
                "signingIn": self.lead.signing_in,
                "error": self.lead.save_error.as_ref().map(|e| &e.message).or(self.lead.install_error.as_ref().map(|(_, msg)| msg)),
                "need": self.status.as_ref().and_then(|s| self.lead.selected.and_then(|h| setup::lead_need_for(h, s))),
                "showSkip": self.status.as_ref().is_some_and(|s| setup::lead_show_skip(self.lead.selected, s, &self.server_features(cx))),
            }),
            SetupStep::Thoughts => json!({
                "probed": self.thoughts.probe.is_some(),
                "mode": self.thoughts.mode.map(|m| format!("{m:?}").to_lowercase()),
                "create": value(&self.thoughts.create, cx),
                "disk": value(&self.thoughts.disk, cx),
                "url": value(&self.thoughts.url, cx),
                "location": value(&self.thoughts.location, cx),
                "user": value(&self.name, cx),
                "configured": self.thoughts_ready(),
                "folderProblem": self.thoughts.folder_problem,
                "checkingPath": self.thoughts.checking_path,
                "canSubmit": self.can_submit_thoughts(cx),
                "busy": self.thoughts.busy,
                "error": self.thoughts.error.as_ref().map(|e| &e.message),
            }),
        };
        let hosts_read = self.hosts.read(cx);
        let update_server_error = self
            .update_server_error
            .clone()
            .or_else(|| hosts_read.update_error.as_ref().map(|e| e.message.clone()));
        json!({
            "step": self.step.index(),
            "stepName": self.step.as_str(),
            "server": self.server_name(cx),
            "remote": !self.is_local_server(cx),
            "unsupported": self.unsupported,
            "updateServer": {
                "updating": hosts_read.updating,
                "work": hosts_read.work_label(),
                "error": update_server_error,
            },
            "cliUpdating": self.cli_updating,
            "config": config,
            "user": value(&self.name, cx),
            "canContinue": self.can_continue(cx),
            "done": self.status.as_ref().map(|s| json!({
                "clis": step_done(SetupStep::Clis, s),
                "lead": step_done(SetupStep::Lead, s),
                "thoughts": step_done(SetupStep::Thoughts, s),
            })),
            "state": step_state,
        })
    }
}

fn combined_output(stdout: &str, stderr: &str) -> Option<String> {
    let text = [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}
