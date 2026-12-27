//! The setup wizard (`routes/Onboarding.tsx`): name, the CLI, the agents and the thoughts repo.
//! The CLI's config is written only by `init_thoughts_repo`, which runs the CLI (ADR-0002).

mod view;

use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _, PathPromptOptions,
    Subscription, Window,
};
use gpui_component::input::{InputEvent, InputState};
use hyprlayer_core::agents::HarnessCounts;
use hyprlayer_core::hyprcli::AiStatus;
use hyprlayer_core::process::binaries::{BinaryKind, BinaryState, BinaryStatus};
use hyprlayer_core::runtime::projects::{
    BootstrapResult, ConfigSummary, ThoughtsProbe, ThoughtsSource,
};
use hyprlayer_core::runtime::settings_service::{CliInstallMethod, CliInstallMethodId};
use hyprlayer_core::storage_path::PathStyle;
use serde_json::{Value, json};

use crate::error::UiError;
use crate::features::terminal::{Kind, SetupCommand, TerminalView};
use crate::query::Query;
use crate::services::Services;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Name = 1,
    Cli,
    Agents,
    Thoughts,
}

impl Step {
    fn next(self) -> Self {
        match self {
            Self::Name => Self::Cli,
            Self::Cli => Self::Agents,
            Self::Agents | Self::Thoughts => Self::Thoughts,
        }
    }

    fn back(self) -> Self {
        match self {
            Self::Name | Self::Cli => Self::Name,
            Self::Agents => Self::Cli,
            Self::Thoughts => Self::Agents,
        }
    }
}

/// Exit, Skip, Keep, or a finished setup: the desktop closes the wizard for this launch.
pub struct Close;

#[derive(Default)]
struct Cli {
    asked: bool,
    methods: Option<Result<Vec<CliInstallMethod>, UiError>>,
    installing: Option<CliInstallMethodId>,
    installed: bool,
    install_error: Option<String>,
    terminal: Option<(CliInstallMethod, Entity<TerminalView>)>,
    terminal_exited: bool,
    redetecting: bool,
    locating: bool,
    locate_error: Option<String>,
    copied: Option<CliInstallMethodId>,
}

enum Phase {
    Idle,
    Running(Entity<TerminalView>),
    Checking,
}

struct Agents {
    status: Option<Result<AiStatus, UiError>>,
    counts: Option<Vec<HarnessCounts>>,
    phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Create,
    Clone,
    Disk,
}

struct Thoughts {
    probe: Option<Result<ThoughtsProbe, UiError>>,
    /// `None` until the probe seeds it.
    mode: Option<Mode>,
    create: Entity<InputState>,
    disk: Entity<InputState>,
    url: Entity<InputState>,
    location: Entity<InputState>,
    busy: bool,
    error: Option<UiError>,
}

pub struct Onboarding {
    services: Services,
    bootstrap: Entity<Query<(), BootstrapResult>>,
    step: Step,
    name: Entity<InputState>,
    prefilled: bool,
    /// The server's OS login, the name used when the CLI config names no thoughts user.
    login: Option<String>,
    cli: Cli,
    agents: Agents,
    thoughts: Thoughts,
    focus: FocusHandle,
    /// Field values from a read that landed without a window; set at the next render.
    pending: Vec<(Entity<InputState>, String)>,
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

fn value(input: &Entity<InputState>, cx: &gpui::App) -> String {
    input.read(cx).value().to_string()
}

pub fn hyprlayer(binaries: &[BinaryStatus]) -> Option<&BinaryStatus> {
    binaries.iter().find(|b| b.kind == BinaryKind::Hyprlayer)
}

/// A file dialog's pick; cancelled, failed or empty is none.
fn first_path<E>(picked: Result<gpui::Result<Option<Vec<PathBuf>>>, E>) -> Option<PathBuf> {
    picked
        .ok()
        .and_then(Result::ok)
        .flatten()
        .and_then(|paths| paths.into_iter().next())
}

impl Onboarding {
    pub fn new(
        services: Services,
        bootstrap: Entity<Query<(), BootstrapResult>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = input(window, cx, "e.g. alice");
        let windows_server = services
            .connection
            .read(cx)
            .client()
            .and_then(|c| c.server_os().and_then(PathStyle::for_os))
            == Some(PathStyle::Windows);
        let repo_placeholder = if windows_server {
            r"C:\path\to\your\repo"
        } else {
            "/path/to/your/repo"
        };
        let thoughts = Thoughts {
            probe: None,
            mode: None,
            create: input(window, cx, "~/thoughts"),
            disk: input(window, cx, repo_placeholder),
            url: input(window, cx, "https://github.com/user/thoughts.git"),
            location: input(window, cx, "~/thoughts"),
            busy: false,
            error: None,
        };
        let me = cx.entity().downgrade();
        let subscriptions: Vec<Subscription> = [
            cx.observe(&bootstrap, |this, _, cx| {
                this.sync(cx);
                cx.notify();
            }),
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } if this.can_continue(cx) => {
                        this.next(window, cx);
                    }
                    _ => {}
                },
            ),
            // Window-wide, as the webview's `useEscape` and Enter-to-continue are.
            cx.intercept_keystrokes(move |event, window, cx| {
                let k = &event.keystroke;
                let bare = !k.modifiers.modified();
                let Some(me) = me.upgrade() else { return };
                let (field, terminal) = me.read(cx).typing(window, cx);
                match (bare && !terminal, k.key.as_str(), field) {
                    (true, "escape", _) => {
                        me.update(cx, |this, cx| this.exit(cx));
                        cx.stop_propagation();
                    }
                    (true, "enter", false) if me.read(cx).can_continue(cx) => {
                        me.update(cx, |this, cx| this.next(window, cx));
                        cx.stop_propagation();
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
                cx.subscribe(field, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            }),
        )
        .collect();
        let mut this = Self {
            services,
            bootstrap,
            step: Step::Name,
            name,
            prefilled: false,
            login: None,
            cli: Cli::default(),
            agents: Agents {
                status: None,
                counts: None,
                phase: Phase::Idle,
            },
            thoughts,
            focus: cx.focus_handle(),
            pending: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.services.call(
            |c| async move { c.default_username().await },
            |this: &mut Self, result, cx| {
                if let Ok(user) = result {
                    this.login = Some(user);
                    this.prefill(cx);
                }
            },
            cx,
        );
        let focus = this.name.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        this.sync(cx);
        this
    }

    /// The thoughts user the CLI config already names, once bootstrap has read it.
    fn configured_user(&self, cx: &gpui::App) -> Option<Option<String>> {
        self.bootstrap.read(cx).last().map(|b| match &b.config {
            ConfigSummary::Ready { user, .. } if !user.is_empty() => Some(user.clone()),
            _ => None,
        })
    }

    /// Prefilled once, and only into an empty field: the configured thoughts user, else the
    /// OS login. Waits for bootstrap so the login never stands in for a configured name.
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

    fn binaries<'a>(&self, cx: &'a gpui::App) -> Option<&'a [BinaryStatus]> {
        self.bootstrap.read(cx).last().map(|b| &b.binaries[..])
    }

    fn cli_ok(&self, cx: &gpui::App) -> bool {
        self.binaries(cx)
            .and_then(hyprlayer)
            .is_some_and(|b| b.state == BinaryState::Ok)
    }

    fn agents_ok(&self) -> bool {
        matches!(&self.agents.status, Some(Ok(s)) if s.installed)
            && matches!(self.agents.phase, Phase::Idle)
    }

    fn source(&self, cx: &gpui::App) -> Option<ThoughtsSource> {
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

    /// Whether the step's Next is enabled; the thoughts step has Set up instead.
    fn can_continue(&self, cx: &gpui::App) -> bool {
        match self.step {
            Step::Name => !value(&self.name, cx).trim().is_empty(),
            Step::Cli => self.bootstrap.read(cx).last().is_some() && self.cli_ok(cx),
            Step::Agents => self.agents.status.is_some() && self.agents_ok(),
            Step::Thoughts => false,
        }
    }

    /// Whether a field, and whether a setup terminal, has focus: each owns its keys.
    fn typing(&self, window: &Window, cx: &gpui::App) -> (bool, bool) {
        let t = &self.thoughts;
        let field = [&self.name, &t.create, &t.disk, &t.url, &t.location]
            .into_iter()
            .any(|i| i.read(cx).focus_handle(cx).is_focused(window));
        let running = match &self.agents.phase {
            Phase::Running(v) => Some(v),
            _ => None,
        };
        let terminal = self
            .cli
            .terminal
            .as_ref()
            .map(|(_, v)| v)
            .into_iter()
            .chain(running)
            .any(|v| v.read(cx).focus_handle(cx).is_focused(window));
        (field, terminal)
    }

    /// Starts the reads the current step shows, once.
    fn sync(&mut self, cx: &mut Context<Self>) {
        self.prefill(cx);
        let ready = self.bootstrap.read(cx).last().is_some();
        if self.step == Step::Cli && ready && !self.cli_ok(cx) && !self.cli.asked {
            self.cli.asked = true;
            self.services.call(
                |c| async move { c.detect_cli_install_methods().await },
                |this: &mut Self, result, cx| {
                    this.cli.methods = Some(result);
                    cx.notify();
                },
                cx,
            );
        }
    }

    fn go(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        if step == self.step {
            return;
        }
        self.release(cx);
        self.step = step;
        match step {
            Step::Agents => self.read_agents(cx),
            Step::Thoughts => self.enter_thoughts(cx),
            Step::Name | Step::Cli => {}
        }
        let focus = match step {
            Step::Name => self.name.read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        };
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        self.sync(cx);
        cx.notify();
    }

    pub fn next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_continue(cx) {
            self.go(self.step.next(), window, cx);
        }
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go(self.step.back(), window, cx);
    }

    pub fn exit(&mut self, cx: &mut Context<Self>) {
        self.release(cx);
        cx.emit(Close);
    }

    /// Leaving a step ends its setup terminal and the step's own state, as an unmount does.
    fn release(&mut self, cx: &mut Context<Self>) {
        if let Some((_, view)) = self.cli.terminal.take() {
            view.update(cx, |v, cx| v.close(cx));
        }
        if let Phase::Running(view) = std::mem::replace(&mut self.agents.phase, Phase::Idle) {
            view.update(cx, |v, cx| v.close(cx));
        }
        let (asked, methods) = (self.cli.asked, self.cli.methods.take());
        self.cli = Cli {
            asked,
            methods,
            ..Cli::default()
        };
    }

    /// Back from a finished install closes its terminal.
    pub fn close_install(&mut self, cx: &mut Context<Self>) {
        if let Some((_, view)) = self.cli.terminal.take() {
            view.update(cx, |v, cx| v.close(cx));
        }
        cx.notify();
    }

    pub fn install(
        &mut self,
        method: CliInstallMethod,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cli.install_error = None;
        if method.in_terminal {
            self.cli.terminal_exited = false;
            let view = self.setup_terminal(SetupCommand::Shell(method.command.clone()), window, cx);
            self.cli.terminal = Some((method, view));
        } else {
            let id = method.id;
            self.cli.installing = Some(id);
            self.services.call(
                move |c| async move { c.install_hyprlayer_cli(id).await },
                |this: &mut Self, result, cx| {
                    this.cli.installing = None;
                    match result {
                        Ok(()) => {
                            this.cli.installed = true;
                            this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                        }
                        Err(e) => this.cli.install_error = Some(e.message),
                    }
                    cx.notify();
                },
                cx,
            );
        }
        cx.notify();
    }

    pub fn redetect(&mut self, cx: &mut Context<Self>) {
        self.cli.redetecting = true;
        self.services.call(
            |c| async move { c.redetect_binaries().await },
            |this: &mut Self, result, cx| {
                this.cli.redetecting = false;
                if result.is_ok() {
                    this.bootstrap.update(cx, |q, cx| q.invalidate(cx));
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn locate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Locate hyprlayer".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = first_path(picked.await) else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.set_override(path.display().to_string(), cx)
            });
        })
        .detach();
    }

    /// Locate's second half, once a path is picked.
    pub fn set_override(&mut self, path: String, cx: &mut Context<Self>) {
        self.cli.locating = true;
        self.cli.locate_error = None;
        self.services.call(
            move |c| async move {
                c.set_binary_override(BinaryKind::Hyprlayer, Some(path))
                    .await
            },
            |this: &mut Self, result, cx| {
                this.cli.locating = false;
                match result {
                    Ok(_) => this.bootstrap.update(cx, |q, cx| q.invalidate(cx)),
                    Err(e) => this.cli.locate_error = Some(e.message),
                }
                cx.notify();
            },
            cx,
        );
        cx.notify();
    }

    fn copy(&mut self, method: &CliInstallMethod, cx: &mut Context<Self>) {
        crate::effects::run(
            crate::effects::Effect::Copy {
                text: method.command.clone(),
            },
            cx,
        );
        let id = method.id;
        self.cli.copied = Some(id);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.cli.copied == Some(id) {
                    this.cli.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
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
        cx.observe(&view, |this, view, cx| {
            if view.read(cx).exited().is_some() {
                this.terminal_exited(&view, cx);
            }
        })
        .detach();
        let focus = view.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        view
    }

    fn terminal_exited(&mut self, view: &Entity<TerminalView>, cx: &mut Context<Self>) {
        let cli = self.cli.terminal.as_ref().is_some_and(|(_, v)| v == view);
        if cli && !self.cli.terminal_exited {
            self.cli.terminal_exited = true;
            self.redetect(cx);
        }
        if matches!(&self.agents.phase, Phase::Running(v) if v == view) {
            self.agents.phase = Phase::Checking;
            self.read_agents(cx);
        }
    }

    fn read_agents(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.agents.phase, Phase::Checking) {
            self.agents.status = None;
        }
        self.services.call(
            |c| async move { c.get_ai_status().await },
            |this: &mut Self, result, cx| {
                this.agents.status = Some(result);
                this.agents.phase = Phase::Idle;
                cx.notify();
            },
            cx,
        );
        self.services.call(
            |c| async move { c.agent_harness_counts().await },
            |this: &mut Self, result, cx| {
                this.agents.counts = result.ok();
                cx.notify();
            },
            cx,
        );
    }

    pub fn repair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let args = vec!["ai".to_string(), "reinstall".to_string()];
        let view = self.setup_terminal(SetupCommand::Cli(args), window, cx);
        self.agents.phase = Phase::Running(view);
        cx.notify();
    }

    fn enter_thoughts(&mut self, cx: &mut Context<Self>) {
        self.thoughts.probe = None;
        self.thoughts.mode = None;
        self.thoughts.error = None;
        self.services.call(
            |c| async move { c.probe_default_thoughts().await },
            |this: &mut Self, result, cx| {
                this.thoughts.probe = Some(result);
                this.seed(cx);
                cx.notify();
            },
            cx,
        );
    }

    fn default_location(&self) -> String {
        match &self.thoughts.probe {
            Some(Ok(p)) => p.default_path.clone(),
            _ => "~/thoughts".into(),
        }
    }

    /// A git repo at the default path opens it; anything else creates one there.
    fn seed(&mut self, cx: &mut Context<Self>) {
        let (mode, path) = match &self.thoughts.probe {
            Some(Ok(p)) if p.is_git_repo => (Mode::Disk, p.default_path.clone()),
            Some(Ok(p)) => (Mode::Create, p.default_path.clone()),
            _ => (Mode::Create, "~/thoughts".to_string()),
        };
        let field = match mode {
            Mode::Disk => self.thoughts.disk.clone(),
            _ => self.thoughts.create.clone(),
        };
        self.thoughts.mode = Some(mode);
        self.pending.push((field, path));
        cx.notify();
    }

    fn apply_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (field, v) in std::mem::take(&mut self.pending) {
            field.update(cx, |f, cx| f.set_value(v, window, cx));
        }
    }

    /// `RepoSourcePicker.setMode`: another mode starts from its defaults.
    pub fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.thoughts.mode.is_none_or(|current| current == mode) {
            return;
        }
        let default = self.default_location();
        let t = &self.thoughts;
        let fields: Vec<(Entity<InputState>, String)> = match mode {
            Mode::Clone => vec![
                (t.url.clone(), String::new()),
                (t.location.clone(), default),
            ],
            Mode::Disk => vec![(t.disk.clone(), String::new())],
            Mode::Create => vec![(t.create.clone(), default)],
        };
        for (field, v) in fields {
            field.update(cx, |f, cx| f.set_value(v, window, cx));
        }
        self.thoughts.mode = Some(mode);
        cx.notify();
    }

    fn browse(
        &mut self,
        field: Entity<InputState>,
        title: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(title.into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            if let Some(path) = first_path(picked.await) {
                let _ = field.update_in(cx, |f, window, cx| {
                    f.set_value(path.display().to_string(), window, cx)
                });
            }
        })
        .detach();
    }

    pub fn set_up(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source(cx).filter(|_| !self.thoughts.busy) else {
            return;
        };
        let user = value(&self.name, cx);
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

    fn configured(&self, cx: &gpui::App) -> bool {
        matches!(
            self.bootstrap.read(cx).last().map(|b| &b.config),
            Some(ConfigSummary::Ready {
                configured: true,
                ..
            })
        )
    }

    pub fn dump(&self, cx: &gpui::App) -> Value {
        let step = match self.step {
            Step::Name => json!({
                "user": value(&self.name, cx),
                "prefilled": self.prefilled,
            }),
            Step::Cli => {
                let hl = self.binaries(cx).and_then(hyprlayer);
                json!({
                    "loading": self.bootstrap.read(cx).last().is_none(),
                    "installed": self.cli_ok(cx),
                    "version": hl.and_then(|b| b.version.clone()),
                    "methods": match &self.cli.methods {
                        Some(Ok(m)) => json!(m.iter().map(|m| json!({
                            "id": format!("{:?}", m.id).to_lowercase(),
                            "available": m.available,
                            "inTerminal": m.in_terminal,
                        })).collect::<Vec<_>>()),
                        Some(Err(e)) => json!({ "error": e.message }),
                        None => Value::Null,
                    },
                    "installing": self.cli.installing.is_some(),
                    "installError": self.cli.install_error,
                    "terminal": self.cli.terminal.as_ref().map(|(m, v)| json!({
                        "method": m.label,
                        "view": v.read(cx).dump(),
                    })),
                    "terminalExited": self.cli.terminal_exited,
                    "locateError": self.cli.locate_error,
                    "copied": self.cli.copied.is_some(),
                })
            }
            Step::Agents => json!({
                "loading": self.agents.status.is_none(),
                "installed": matches!(&self.agents.status, Some(Ok(s)) if s.installed),
                "error": match &self.agents.status {
                    Some(Err(e)) => Some(&e.message),
                    _ => None,
                },
                "platforms": match &self.agents.status {
                    Some(Ok(s)) => json!(s.platforms.iter().map(|p| json!({
                        "id": p.id,
                        "installed": p.installed,
                        "counts": self.agents.counts.as_ref().and_then(|c| c.iter().find(|c| c.platform_id == p.id)).map(|c| [c.agents, c.skills]),
                    })).collect::<Vec<_>>()),
                    _ => Value::Null,
                },
                "phase": match &self.agents.phase {
                    Phase::Idle => "idle",
                    Phase::Running(_) => "running",
                    Phase::Checking => "checking",
                },
            }),
            Step::Thoughts => {
                let t = &self.thoughts;
                json!({
                    "probed": t.probe.is_some(),
                    "mode": t.mode.map(|m| format!("{m:?}").to_lowercase()),
                    "create": value(&t.create, cx),
                    "disk": value(&t.disk, cx),
                    "url": value(&t.url, cx),
                    "location": value(&t.location, cx),
                    "configured": self.configured(cx),
                    "canSubmit": self.source(cx).is_some(),
                    "busy": t.busy,
                    "error": t.error.as_ref().map(|e| &e.message),
                })
            }
        };
        json!({
            "step": self.step as u8,
            "config": self.bootstrap.read(cx).last().map(|b| match b.config {
                ConfigSummary::Missing { .. } => "missing",
                ConfigSummary::Error { .. } => "error",
                ConfigSummary::Ready { .. } => "ready",
            }),
            "user": value(&self.name, cx),
            "canContinue": self.can_continue(cx),
            "state": step,
        })
    }
}
