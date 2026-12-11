//! One workstream's dock (`ScriptDock`): the header, and the body its tab shows.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    canvas, div, linear_color_stop, linear_gradient, point, AnyElement, App, AppContext as _,
    Context, Div, DragMoveEvent, EmptyView, Entity, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Point, Render, ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_models::{RunPhase, ScriptKind, ScriptRuntime, ScriptStatus};
use hyprlayer_ui::fonts;
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::{zpx, BASE_REM};
use hyprlayer_ui::splitter::{self, Axis, Extent};
use hyprlayer_ui::theme::{tokens, Tokens};
use hyprlayer_ui::track::{tip, tracked};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{json, Value};

use super::state::{Dock, DockTab, Position, Shown, WsDock};
use super::state::{HEIGHT_MAX, HEIGHT_MIN};
use super::Scripts;
use crate::connection::Connection;
use crate::events::Topic;
use crate::features::terminal::{Kind, Lifecycle, TerminalView};
use crate::io::Io;
use crate::keymap;
use crate::navigation::Navigation;
use crate::query::{fetch, Query};

const MAC: bool = cfg!(target_os = "macos");

type Output = Entity<Query<(String, ScriptKind), Option<String>>>;

/// A script shown live (`ScriptDock`'s `view`).
struct Run {
    kind: ScriptKind,
    view: Entity<TerminalView>,
    terminal: Option<String>,
    exited: bool,
    /// Attached to a Run already up, so failing means it ended (`onDead`).
    attached: bool,
    _life: Subscription,
}

/// What the body shows; render and the dump read the same answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Body {
    Hidden,
    Shell(u32),
    Script,
    Output,
    Idle,
    Setup,
}

impl Body {
    fn name(self) -> Option<&'static str> {
        match self {
            Self::Hidden => None,
            Self::Shell(_) => Some("terminal"),
            Self::Script => Some("script"),
            Self::Output => Some("output"),
            Self::Idle => Some("idle"),
            Self::Setup => Some("setup"),
        }
    }
}

/// The Run button's menu; `Closed` keeps the press that closed it, so that press doesn't reopen it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Menu {
    Open,
    Closed(Option<Point<Pixels>>),
}

struct Resize;

pub struct DockView {
    ws: String,
    project: String,
    scripts: WeakEntity<Scripts>,
    nav: WeakEntity<Navigation>,
    shell_focus: FocusHandle,
    connection: Entity<Connection>,
    io: Io,
    settings: Entity<Query<String, ScriptSettings>>,
    runtime: Entity<Query<String, ScriptRuntime>>,
    setup_output: Output,
    run_output: Output,
    /// Output hidden by Clear until a read that started after it lands, by the fetch count then.
    cleared: HashMap<ScriptKind, u64>,
    run: Option<Run>,
    /// The last Run terminal the runtime reported, so only a change attaches.
    live: Option<String>,
    shells: HashMap<u32, (Entity<TerminalView>, Subscription)>,
    outputs: HashMap<ScriptKind, (String, Entity<TerminalView>)>,
    /// `scripts.run` waits for the scripts to load (`pendingRun`).
    pending: bool,
    visible: bool,
    menu: Menu,
    tabs_scroll: ScrollHandle,
    /// (left, right) clipped, as last drawn.
    tabs_overflow: (bool, bool),
    #[cfg(test)]
    view_creations: usize,
    #[cfg(test)]
    focus_requests: usize,
    _subscriptions: Vec<Subscription>,
}

fn output_query(
    ws: &str,
    kind: ScriptKind,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<DockView>,
) -> Output {
    let read = fetch(
        |c: Arc<RpcClient>, (ws, kind): (String, ScriptKind)| async move {
            c.get_script_output(ws, kind).await
        },
    );
    let (connection, io) = (connection.clone(), io.clone());
    let key = (ws.to_string(), kind);
    let scope_ws = ws.to_string();
    cx.new(|cx| {
        Query::new(key, &[Topic::Scripts], read, connection, io, cx)
            .with_scope(crate::events::for_script(scope_ws, kind))
    })
}

impl DockView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ws: String,
        project: String,
        scripts: WeakEntity<Scripts>,
        nav: WeakEntity<Navigation>,
        shell_focus: FocusHandle,
        connection: Entity<Connection>,
        io: Io,
        initial_ws: WsDock,
        initial_position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = {
            let (connection, io) = (connection.clone(), io.clone());
            let read =
                fetch(|c: Arc<RpcClient>, path: String| async move { c.get_scripts(path).await });
            cx.new(|cx| {
                // `set_scripts` writes `.hyprlayer/settings.toml` into the repo, which raises
                // `WorktreeChanged` on watched worktrees; focus also refreshes edits made elsewhere.
                let mut q = Query::new(
                    project.clone(),
                    &[Topic::Bootstrap, Topic::Worktree],
                    read,
                    connection,
                    io,
                    cx,
                );
                q.reread_on_focus(|_| Duration::ZERO, cx);
                q
            })
        };
        let runtime = {
            let (connection, io) = (connection.clone(), io.clone());
            let read =
                fetch(
                    |c: Arc<RpcClient>, ws: String| async move { c.get_script_runtime(ws).await },
                );
            let scope_ws = ws.clone();
            cx.new(|cx| {
                Query::new(ws.clone(), &[Topic::Scripts], read, connection, io, cx)
                    .with_scope(crate::events::for_workstream(scope_ws))
            })
        };
        let setup_output = output_query(&ws, ScriptKind::Setup, &connection, &io, cx);
        let run_output = output_query(&ws, ScriptKind::Run, &connection, &io, cx);
        let mut subscriptions = vec![
            cx.observe_in(&runtime, window, |this, _, window, cx| {
                this.follow_live(window, cx);
                this.sync_views(window, cx);
                cx.notify();
            }),
            cx.observe_in(&settings, window, |this, _, window, cx| {
                this.drain(window, cx);
                cx.notify();
            }),
            cx.observe_in(&setup_output, window, |this, _, window, cx| {
                this.sync_views(window, cx);
                cx.notify();
            }),
            cx.observe_in(&run_output, window, |this, _, window, cx| {
                this.sync_views(window, cx);
                cx.notify();
            }),
        ];
        if let Some(scripts_entity) = scripts.upgrade() {
            subscriptions.push(
                cx.observe_in(&scripts_entity, window, |this, _, window, cx| {
                    if this.visible {
                        this.sync_views(window, cx);
                    }
                    cx.notify();
                }),
            );
        }
        let visible = initial_ws.open();
        let mut this = Self {
            ws,
            project,
            scripts,
            nav,
            shell_focus,
            connection,
            io,
            settings,
            runtime,
            setup_output,
            run_output,
            cleared: HashMap::new(),
            run: None,
            live: None,
            shells: HashMap::new(),
            outputs: HashMap::new(),
            pending: false,
            visible,
            menu: Menu::Closed(None),
            tabs_scroll: ScrollHandle::new(),
            tabs_overflow: (false, false),
            #[cfg(test)]
            view_creations: 0,
            #[cfg(test)]
            focus_requests: 0,
            _subscriptions: subscriptions,
        };
        this.sync_views_for(&initial_ws, initial_position, window, cx);
        this
    }

    pub(super) fn project(&self) -> &str {
        &self.project
    }

    pub(super) fn set_settings(&self, scripts: ScriptSettings, cx: &mut App) {
        self.settings.update(cx, |q, cx| q.set(scripts, cx));
    }

    fn command(&self, kind: ScriptKind, cx: &App) -> String {
        self.settings
            .read(cx)
            .last()
            .map(|s| match kind {
                ScriptKind::Setup => s.setup.clone(),
                ScriptKind::Run => s.run.clone(),
                ScriptKind::Archive => s.archive.clone(),
            })
            .unwrap_or_default()
    }

    fn can_run(&self, kind: ScriptKind, cx: &App) -> bool {
        !self.command(kind, cx).trim().is_empty()
    }

    fn status(&self, kind: ScriptKind, cx: &App) -> Option<ScriptStatus> {
        self.runtime
            .read(cx)
            .last()?
            .statuses
            .iter()
            .find(|s| s.kind == kind)
            .cloned()
    }

    fn output_query(&self, kind: ScriptKind) -> &Output {
        match kind {
            ScriptKind::Setup => &self.setup_output,
            ScriptKind::Run | ScriptKind::Archive => &self.run_output,
        }
    }

    fn has_output(&self, kind: ScriptKind, cx: &App) -> bool {
        let q = self.output_query(kind).read(cx);
        let hidden = self
            .cleared
            .get(&kind)
            .is_some_and(|&at| !(q.fetches() > at && q.settled()));
        !hidden && q.last().and_then(|o| o.as_ref()).is_some()
    }

    fn output(&self, kind: ScriptKind, cx: &App) -> Option<String> {
        let q = self.output_query(kind).read(cx);
        let hidden = self
            .cleared
            .get(&kind)
            .is_some_and(|&at| !(q.fetches() > at && q.settled()));
        q.last().cloned().flatten().filter(|_| !hidden)
    }

    fn port(&self, running: Option<u16>, cx: &App) -> Option<u16> {
        running.or_else(|| self.runtime.read(cx).last().and_then(|r| r.port))
    }

    fn body(&self, ws: &WsDock, position: Position, cx: &App) -> Body {
        if !ws.open() || ws.folded(position) {
            return Body::Hidden;
        }
        match ws.tab {
            DockTab::Terminal(n) => Body::Shell(n),
            tab if self
                .run
                .as_ref()
                .is_some_and(|r| DockTab::from(r.kind) == tab) =>
            {
                Body::Script
            }
            DockTab::Run if self.has_output(ScriptKind::Run, cx) => Body::Output,
            DockTab::Run => Body::Idle,
            DockTab::Setup => Body::Setup,
        }
    }

    fn update_ws(&self, cx: &mut App, f: impl FnOnce(&mut WsDock)) {
        let ws = self.ws.clone();
        let _ = self.scripts.update(cx, |s, cx| s.update_ws(&ws, f, cx));
    }

    fn holds_focus(&self, window: &Window, cx: &App) -> bool {
        self.shells
            .values()
            .map(|(v, _)| v)
            .chain(self.run.as_ref().map(|r| &r.view))
            .chain(self.outputs.values().map(|(_, v)| v))
            .any(|v| v.focus_handle(cx).contains_focused(window, cx))
    }

    /// `ScriptDock` remounts per workstream and position, so its strip starts at the first tab.
    pub(super) fn restart_strip(&mut self) {
        self.tabs_scroll = ScrollHandle::new();
        self.tabs_overflow = (false, false);
    }

    /// A hidden terminal keeps focus otherwise, and no chord would reach the shell.
    pub(super) fn release_focus(&self, window: &mut Window, cx: &mut App) {
        if self.holds_focus(window, cx) {
            let focus = self.shell_focus.clone();
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
    }

    /// Pauses or resumes background refetches when this workstream's scripts dock isn't showing.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.visible = visible;
        self.settings.update(cx, |q, cx| q.set_active(visible, cx));
        self.runtime.update(cx, |q, cx| q.set_active(visible, cx));
        self.setup_output
            .update(cx, |q, cx| q.set_active(visible, cx));
        self.run_output
            .update(cx, |q, cx| q.set_active(visible, cx));
    }

    /// The dock was shown or hidden; an exited run doesn't outlive it (`ScriptDock` unmounts).
    pub fn shown(
        &mut self,
        ws: &WsDock,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = ws.open() && !ws.folded(position);
        self.set_visible(open, cx);
        if open {
            self.settings
                .update(cx, |q, cx| q.refresh(Duration::ZERO, cx));
            self.sync_views_for(ws, position, window, cx);
            self.focus_active_for(ws, position, window, cx);
        } else {
            self.release_focus(window, cx);
            self.drop_exited(None);
        }
        cx.notify();
    }

    fn drop_exited(&mut self, keep: Option<DockTab>) {
        if self
            .run
            .as_ref()
            .is_some_and(|r| r.exited && keep != Some(DockTab::from(r.kind)))
        {
            self.run = None;
        }
    }

    pub fn request_run(
        &mut self,
        ws: &WsDock,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending = true;
        if !self.can_run(ScriptKind::Run, cx)
            && self.connection.read(cx).client().is_some()
            && self.settings.read(cx).settled()
        {
            self.settings.update(cx, |q, cx| q.invalidate(cx));
        }
        self.drain_for(ws, position, window, cx);
    }

    fn drain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((ws, position)) = self.dock_state(cx) {
            self.drain_for(&ws, position, window, cx);
        }
    }

    fn drain_for(
        &mut self,
        ws: &WsDock,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let q = self.settings.read(cx);
        let ready = q.last().is_some() && (self.can_run(ScriptKind::Run, cx) || q.settled());
        if self.pending && ready {
            self.pending = false;
            self.launch_for(ScriptKind::Run, ws, position, window, cx);
        }
    }

    /// `start`: selects the script's tab, then runs it.
    fn start(&mut self, kind: ScriptKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_run(kind, cx) {
            self.update_ws(cx, |d| d.select(kind.into()));
            if let Some((ws, position)) = self.dock_state(cx) {
                self.launch_for(kind, &ws, position, window, cx);
            }
        }
    }

    fn launch_for(
        &mut self,
        kind: ScriptKind,
        ws: &WsDock,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_run(kind, cx) {
            return;
        }
        // Closes the replaced view's stream; a script PTY isn't the view's to kill.
        if let Some(old) = self.run.take() {
            old.view.update(cx, |v, cx| v.close(cx));
        }
        self.run = Some(self.script_view(kind, None, window, cx));
        self.focus_active_for(ws, position, window, cx);
        cx.notify();
    }

    fn script_view(
        &mut self,
        kind: ScriptKind,
        terminal: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Run {
        let script = Kind::Script {
            workstream: self.ws.clone(),
            kind,
        };
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let attached = terminal.is_some();
        let view = cx.new(|cx| {
            TerminalView::new(script, terminal.clone(), None, connection, io, window, cx)
        });
        let life = cx.subscribe_in(&view, window, Self::on_run_life);
        Run {
            kind,
            view,
            terminal,
            exited: false,
            attached,
            _life: life,
        }
    }

    fn on_run_life(
        &mut self,
        view: &Entity<TerminalView>,
        life: &Lifecycle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.run.as_mut().filter(|r| r.view == *view) else {
            return;
        };
        let gone = match life {
            Lifecycle::Opened(terminal) => {
                run.terminal = Some(terminal.clone());
                false
            }
            Lifecycle::Failed if run.attached => true,
            // `onExit`: Setup gives way to its status and output; Run stays, marked exited.
            Lifecycle::Exited | Lifecycle::Failed => {
                run.exited = true;
                run.kind == ScriptKind::Setup
            }
        };
        if gone {
            if view.focus_handle(cx).contains_focused(window, cx) {
                self.shell_focus.focus(window, cx);
            }
            self.run = None;
        }
        cx.notify();
    }

    /// `liveRunId`: a Run that someone started, or that outlived an exited view, attaches.
    fn follow_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let live = self
            .runtime
            .read(cx)
            .current(cx)
            .and_then(|r| r.run_terminal_id.clone());
        if live == self.live {
            return;
        }
        self.live = live.clone();
        let Some(live) = live else { return };
        let attach = self
            .run
            .as_ref()
            .is_none_or(|r| r.exited && r.terminal.as_deref() != Some(live.as_str()));
        if attach {
            self.run = Some(self.script_view(ScriptKind::Run, Some(live), window, cx));
        }
    }

    fn select(&mut self, tab: DockTab, window: &mut Window, cx: &mut Context<Self>) {
        self.update_ws(cx, |d| d.select(tab));
        self.drop_exited(Some(tab));
        self.sync_views(window, cx);
        let wants_focus = matches!(tab, DockTab::Terminal(_))
            || self
                .run
                .as_ref()
                .is_some_and(|r| DockTab::from(r.kind) == tab);
        if wants_focus {
            self.focus_active(window, cx);
        } else {
            self.release_focus(window, cx);
        }
        cx.notify();
    }

    fn add_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_ws(cx, |d| {
            d.add_shell();
        });
        self.sync_views(window, cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    fn close_shell(&mut self, n: u32, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.ws.clone();
        let terminal = self
            .scripts
            .update(cx, |s, cx| {
                let closed = s.dock.ws_mut(&ws).close_shell(n);
                cx.notify();
                closed
            })
            .ok()
            .flatten();
        match self.shells.remove(&n) {
            Some((view, _)) => {
                if view.focus_handle(cx).contains_focused(window, cx) {
                    self.shell_focus.focus(window, cx);
                }
                view.update(cx, |v, cx| v.close(cx));
            }
            None => {
                if let (Some(terminal), Some(client)) =
                    (terminal, self.connection.read(cx).client())
                {
                    self.io.handle().spawn(async move {
                        let _ = client.terminal_close(terminal).await;
                    });
                }
            }
        }
        cx.notify();
    }

    /// `clearOutput`: forgets the kept output, and empties the shown run's screen.
    fn clear(&mut self, kind: ScriptKind, cx: &mut Context<Self>) {
        let shown = self.run.as_ref().filter(|r| r.kind == kind);
        let live = shown.filter(|r| !r.exited).and_then(|r| r.terminal.clone());
        match shown {
            Some(r) if r.exited => self.run = None,
            Some(r) => r.view.update(cx, |v, cx| v.clear(cx)),
            None => {}
        }
        let query = self.output_query(kind).clone();
        self.cleared.insert(kind, query.read(cx).fetches());
        if let Some(client) = self.connection.read(cx).client() {
            let ws = self.ws.clone();
            let done = self
                .io
                .spawn(async move { client.script_clear_output(ws, kind, live).await });
            cx.spawn(async move |_, cx| {
                let _ = done.await;
                query.update(cx, |q, cx| q.invalidate(cx));
            })
            .detach();
        }
        cx.notify();
    }

    fn stop(&self, cx: &mut App) {
        let ws = self.ws.clone();
        let _ = self.scripts.update(cx, |s, cx| s.stop(&ws, cx));
    }

    /// `onEditScripts`: the project's settings dialog.
    fn configure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = Menu::Closed(None);
        let project = self.project.clone();
        let _ = self
            .nav
            .update(cx, |n, cx| n.project_settings(&project, window, cx));
        cx.notify();
    }

    fn run_key(&self, cx: &App) -> Option<String> {
        let overrides = cx
            .try_global::<crate::services::Services>()
            .and_then(|s| s.app_settings(cx))
            .map(|s| s.keybindings.overrides)
            .unwrap_or_default();
        let cmd = keymap::command("scripts.run")?;
        keymap::effective_chord(cmd, &overrides, MAC).map(|c| keymap::format_chord(&c, MAC))
    }

    fn dock_state(&self, cx: &App) -> Option<(WsDock, Position)> {
        self.scripts.upgrade().map(|s| {
            let s = s.read(cx);
            (s.dock.ws(&self.ws), s.dock.position)
        })
    }

    fn sync_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let Some((ws, position)) = self.dock_state(cx) else {
            return;
        };
        self.sync_views_for(&ws, position, window, cx);
    }

    pub(super) fn sync_views_for(
        &mut self,
        ws: &WsDock,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        match self.body(ws, position, cx) {
            Body::Shell(n) => {
                let terminal = ws
                    .shells
                    .iter()
                    .find(|s| s.n == n)
                    .and_then(|s| s.terminal.clone());
                self.shell_view(n, terminal, window, cx);
            }
            Body::Output => {
                self.sync_output_view(ScriptKind::Run, window, cx);
            }
            Body::Setup => {
                self.sync_output_view(ScriptKind::Setup, window, cx);
            }
            Body::Hidden | Body::Script | Body::Idle => {}
        }
    }

    fn sync_output_view(&mut self, kind: ScriptKind, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.output(kind, cx) {
            self.output_view(kind, text, window, cx);
        }
    }

    fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ws, position)) = self.dock_state(cx) else {
            return;
        };
        self.focus_active_for(&ws, position, window, cx);
    }

    fn focus_active_for(
        &mut self,
        ws: &WsDock,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match self.body(ws, position, cx) {
            Body::Shell(n) => self.shells.get(&n).map(|(v, _)| v.clone()),
            Body::Script => self.run.as_ref().map(|r| r.view.clone()),
            Body::Hidden | Body::Output | Body::Idle | Body::Setup => None,
        };
        if let Some(view) = target {
            let focus = view.focus_handle(cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
            #[cfg(test)]
            {
                self.focus_requests += 1;
            }
        }
    }

    fn shell_view(
        &mut self,
        n: u32,
        terminal: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        if let Some((view, _)) = self.shells.get(&n) {
            return view.clone();
        }
        let shell = Kind::Shell {
            workstream: self.ws.clone(),
        };
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let view =
            cx.new(|cx| TerminalView::new(shell, terminal, None, connection, io, window, cx));
        let life = cx.subscribe(&view, move |this, _, life: &Lifecycle, cx| {
            if let Lifecycle::Opened(terminal) = life {
                let terminal = terminal.clone();
                this.update_ws(cx, |d| d.set_terminal(n, terminal));
            }
        });
        self.shells.insert(n, (view.clone(), life));
        #[cfg(test)]
        {
            self.view_creations += 1;
        }
        view
    }

    fn output_view(
        &mut self,
        kind: ScriptKind,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalView> {
        if let Some((_, view)) = self.outputs.get(&kind).filter(|(t, _)| *t == text) {
            return view.clone();
        }
        let output = Kind::Output { text: text.clone() };
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let view = cx.new(|cx| TerminalView::new(output, None, None, connection, io, window, cx));
        self.outputs.insert(kind, (text, view.clone()));
        #[cfg(test)]
        {
            self.view_creations += 1;
        }
        view
    }

    fn resize(&mut self, y: Pixels, window: &Window, cx: &mut Context<Self>) {
        let scale = f32::from(window.rem_size()) / BASE_REM;
        let _ = self.scripts.update(cx, |s, cx| {
            if let Some((height, from)) = s.resizing {
                s.dock.set_height(height + f32::from(from - y) / scale);
                cx.notify();
            }
        });
    }

    pub fn dump(&self, dock: &Dock, running: bool, cx: &App) -> Value {
        let ws = dock.ws(&self.ws);
        let body = self.body(&ws, dock.position, cx);
        let view = match body {
            Body::Shell(n) => self.shells.get(&n).map(|(v, _)| v),
            Body::Script => self.run.as_ref().map(|r| &r.view),
            Body::Output => self.outputs.get(&ScriptKind::Run).map(|(_, v)| v),
            Body::Setup => self
                .output(ScriptKind::Setup, cx)
                .and_then(|_| self.outputs.get(&ScriptKind::Setup).map(|(_, v)| v)),
            Body::Idle | Body::Hidden => None,
        };
        let mut dump = state_dump(&ws, running);
        dump["body"] = json!(body.name());
        dump["view"] = view.map_or(Value::Null, |v| v.read(cx).dump());
        dump["status"] = json!(self.status(ScriptKind::Setup, cx).map(|s| s.phase));
        dump
    }
}

/// A workstream's dock before it has a view.
pub fn state_dump(ws: &WsDock, running: bool) -> Value {
    json!({
        "shown": ws.shown,
        "fold": ws.fold,
        "tab": ws.tab,
        "shells": ws.shells.iter().map(|s| s.n).collect::<Vec<_>>(),
        "running": running,
        "body": null,
        "view": null,
        "status": null,
    })
}

/// Whether the strip hides pills off its (left, right) end.
fn clipped(scroll: &ScrollHandle) -> (bool, bool) {
    let (at, max) = (
        -f32::from(scroll.offset().x),
        f32::from(scroll.max_offset().x),
    );
    (at > 1.0, at < max - 1.0)
}

/// A 24px icon button (`grid h-6 w-6 rounded`).
fn icon_button(id: &'static str, key: Key, cx: &App) -> Stateful<Div> {
    hyprlayer_ui::button::small_icon_button(id, false, cx)
        .rounded(zpx(4.0))
        .child(icon(key, Size::Sm))
}

fn kbd(chord: String, t: Tokens) -> Div {
    hyprlayer_ui::kbd::kbd(chord, &t)
}

/// `Dot pulse`: the working tone with a ring of itself.
fn running_dot(id: &'static str, t: Tokens) -> Div {
    let working = t.stages.research;
    // A spread shadow keeps the dot's 3px radius and draws a rounded square; the ring is its own circle.
    tracked(
        id,
        div()
            .relative()
            .flex_none()
            .size(zpx(6.0))
            .child(
                div()
                    .absolute()
                    .top(zpx(-3.0))
                    .left(zpx(-3.0))
                    .size(zpx(12.0))
                    .rounded_full()
                    .bg(working.opacity(0.25)),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .rounded_full()
                    .bg(working),
            ),
    )
}

/// Bordered, panel-2 and rounded-md: the dock's text buttons.
fn chip_button(id: &'static str, t: Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .rounded(zpx(6.0))
        .border_1()
        .border_color(t.edge)
        .bg(t.panel_2)
        .text_color(t.ink)
        .cursor_pointer()
        .hover(move |s| s.bg(t.edge.opacity(0.6)))
}

/// The terminal's pane; the view insets its grid as Tauri's `absolute inset-2` host.
fn terminal_box(view: Entity<TerminalView>, t: Tokens) -> Div {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .bg(t.surface)
        .child(view)
}

struct Shared {
    dock: Dock,
    running: bool,
    port: Option<u16>,
    shell_name: String,
}

impl DockView {
    #[allow(clippy::too_many_arguments)]
    fn pill(
        &self,
        key: String,
        tab: DockTab,
        active: bool,
        glyph: Key,
        label: SharedString,
        extra: Option<AnyElement>,
        close: Option<u32>,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("scripts-dock:tab:{key}");
        let close = close.map(|n| {
            let close_id = format!("{id}:close");
            tracked(
                close_id.clone(),
                div()
                    .id(SharedString::from(close_id))
                    .relative()
                    .flex_none()
                    .size(zpx(16.0))
                    .rounded(zpx(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(t.ink_dim.opacity(0.7))
                    .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_shell(n, window, cx)
                    }))
                    .child(icon(Key::Close, Size::Xs)),
            )
        });
        let closable = close.is_some();
        tracked(
            id.clone(),
            div()
                .relative()
                .flex_none()
                .h(zpx(30.0))
                .flex()
                .items_center()
                .rounded(zpx(8.0))
                .border_1()
                .typed(Type::Ui)
                .whitespace_nowrap()
                .when(closable, |el| el.pr(zpx(6.0)))
                .map(|el| {
                    if active {
                        el.border_color(t.edge)
                            .bg(t.panel_2)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.ink)
                    } else {
                        el.border_color(gpui::transparent_black())
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.ink_dim)
                            .hover(move |s| s.text_color(t.ink))
                    }
                })
                .child(
                    div()
                        .id(SharedString::from(format!("{id}:select")))
                        .h_full()
                        .flex()
                        .items_center()
                        .gap(zpx(6.0))
                        .pl(zpx(12.0))
                        .pr(zpx(if closable { 4.0 } else { 12.0 }))
                        .cursor_pointer()
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.select(tab, window, cx)),
                        )
                        .child(
                            div()
                                .text_color(if active { t.accent } else { t.ink_dim })
                                .child(icon(glyph, Size::Sm)),
                        )
                        .child(label)
                        .children(extra),
                )
                .children(close),
        )
        .into_any_element()
    }

    fn render_header(
        &mut self,
        shared: &Shared,
        ws: &WsDock,
        right: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let folded = ws.folded(shared.dock.position);
        let minimize = tracked(
            "scripts-dock:minimize",
            icon_button(
                "scripts-dock:minimize",
                if folded {
                    Key::ChevronRight
                } else {
                    Key::ChevronDown
                },
                cx,
            )
            .tooltip(tip(match (right, folded) {
                (true, true) => "Expand",
                (true, false) => "Collapse",
                (false, _) => "Minimize to sidebar",
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.update_ws(cx, |d| {
                    if right {
                        d.toggle_fold()
                    } else {
                        d.shown = Shown::Closed
                    }
                });
                // Hiding or folding unmounts the body in `ScriptDock`; unfolding remounts and focuses it.
                if let Some((ws, pos)) = this.dock_state(cx) {
                    this.shown(&ws, pos, window, cx);
                }
            })),
        );
        let position = tracked(
            "scripts-dock:position",
            icon_button(
                "scripts-dock:position",
                if right { Key::PanelBottom } else { Key::Panels },
                cx,
            )
            .tooltip(tip(if right {
                "Dock to bottom"
            } else {
                "Dock to right sidebar"
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                let _ = this.scripts.update(cx, |s, cx| {
                    s.dock.toggle_position();
                    cx.notify();
                });
            })),
        );
        let setup_status = self.status(ScriptKind::Setup, cx).map(|s| s.phase);
        let scripts = [
            (ScriptKind::Setup, "setup", Key::Tool, "Setup"),
            (ScriptKind::Run, "run", Key::Run, "Run"),
        ];
        let mut strip: Vec<AnyElement> = scripts
            .into_iter()
            .map(|(kind, key, glyph, name)| {
                let tab = DockTab::from(kind);
                let extra = match kind {
                    ScriptKind::Run => shared
                        .running
                        .then(|| running_dot("scripts-dock:tab:run:running", t).into_any_element()),
                    _ => match setup_status {
                        Some(RunPhase::Passed) => Some(
                            div()
                                .text_color(t.ok)
                                .child(icon(Key::Check, Size::Xs))
                                .into_any_element(),
                        ),
                        Some(RunPhase::Failed) => Some(
                            div()
                                .text_color(t.bad_ink)
                                .child(icon(Key::Warning, Size::Xs))
                                .into_any_element(),
                        ),
                        _ => None,
                    },
                };
                self.pill(
                    key.into(),
                    tab,
                    ws.tab == tab,
                    glyph,
                    name.into(),
                    extra,
                    None,
                    t,
                    cx,
                )
            })
            .collect();
        if !ws.shells.is_empty() {
            strip.push(
                div()
                    .flex_none()
                    .mx(zpx(4.0))
                    .h(zpx(16.0))
                    .w(zpx(1.0))
                    .bg(t.edge)
                    .into_any_element(),
            );
        }
        let name: SharedString = shared.shell_name.clone().into();
        for shell in &ws.shells {
            let tab = DockTab::Terminal(shell.n);
            strip.push(self.pill(
                format!("terminal:{}", shell.n),
                tab,
                ws.tab == tab,
                Key::Terminal,
                name.clone(),
                None,
                Some(shell.n),
                t,
                cx,
            ));
        }
        let new_terminal = tracked(
            "scripts-dock:new-terminal",
            icon_button("scripts-dock:new-terminal", Key::Add, cx)
                .tooltip(tip("New terminal"))
                .on_click(cx.listener(|this, _, window, cx| this.add_shell(window, cx))),
        );
        let tabs = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .child(self.render_strip(strip, t, cx))
            .child(new_terminal);

        let active = match ws.tab {
            DockTab::Setup => Some(ScriptKind::Setup),
            DockTab::Run => Some(ScriptKind::Run),
            DockTab::Terminal(_) => None,
        };
        let main = match active {
            Some(ScriptKind::Setup) => ScriptKind::Setup,
            _ => ScriptKind::Run,
        };
        let open_port = shared.port.filter(|_| shared.running).map(|port| {
            tracked(
                "scripts-dock:open-port",
                chip_button("scripts-dock:open-port", t)
                    .h(zpx(28.0))
                    .px(zpx(10.0))
                    .gap(zpx(6.0))
                    .typed(Type::Ui)
                    .on_click(move |_, _, cx| {
                        crate::effects::open_link(format!("http://localhost:{port}"), cx)
                    })
                    .child(
                        div()
                            .text_color(t.ink_dim)
                            .child(icon(Key::Globe, Size::Sm)),
                    )
                    .child("Open")
                    .child(
                        div()
                            .font_family(fonts::MONO)
                            .text_color(t.brand)
                            .child(format!(":{port}")),
                    ),
            )
        });
        let clear = active.map(|kind| {
            let can =
                self.run.as_ref().is_some_and(|r| r.kind == kind) || self.has_output(kind, cx);
            tracked(
                "scripts-dock:clear",
                icon_button("scripts-dock:clear", Key::Clear, cx)
                    .when(!can, |el| el.opacity(0.4).cursor_default())
                    .when(can, |el| {
                        el.tooltip(tip("Clear output"))
                            .on_click(cx.listener(move |this, _, _, cx| this.clear(kind, cx)))
                    }),
            )
        });
        let run_split = self.render_run_split(shared, main, right, t, cx);
        div()
            .size_full()
            .flex()
            .items_center()
            .gap(zpx(4.0))
            .px(zpx(8.0))
            .py(zpx(4.0))
            .border_b_1()
            .border_color(t.edge)
            .child(minimize)
            .child(position)
            .child(tabs)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(8.0))
                    .children(open_port)
                    .children(clear)
                    .child(run_split),
            )
            .into_any_element()
    }

    /// `ScrollableTabStrip`: the pills scroll sideways, with a nudge at each clipped end.
    fn render_strip(&mut self, strip: Vec<AnyElement>, t: Tokens, cx: &mut Context<Self>) -> Div {
        let scroll = self.tabs_scroll.clone();
        let overflow = clipped(&scroll);
        self.tabs_overflow = overflow;
        let nudge = |id: &'static str, right: bool| {
            let scroll = scroll.clone();
            tracked(
                id,
                div()
                    .id(id)
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .map(|el| if right { el.right_0() } else { el.left_0() })
                    .flex()
                    .items_center()
                    .pl(zpx(if right { 24.0 } else { 4.0 }))
                    .pr(zpx(if right { 4.0 } else { 24.0 }))
                    .bg(linear_gradient(
                        if right { 270.0 } else { 90.0 },
                        linear_color_stop(t.panel, 0.5),
                        linear_color_stop(t.panel.opacity(0.0), 1.0),
                    ))
                    .text_color(t.ink_dim)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(t.ink))
                    .on_click(move |_, window, cx| {
                        let step = f32::from(scroll.bounds().size.width) * 0.7;
                        let max = f32::from(scroll.max_offset().x);
                        let at = -f32::from(scroll.offset().x);
                        let to = if right { at + step } else { at - step }.clamp(0.0, max);
                        scroll.set_offset(point(gpui::px(-to), gpui::px(0.0)));
                        window.refresh();
                        cx.stop_propagation();
                    })
                    .child(icon(
                        if right {
                            Key::ChevronRight
                        } else {
                            Key::ChevronLeft
                        },
                        Size::Md,
                    )),
            )
        };
        let (view, follow) = (cx.entity(), scroll.clone());
        div()
            .relative()
            .min_w_0()
            .flex()
            .items_center()
            .child(
                div()
                    .id("scripts-dock:tabs")
                    .min_w_0()
                    .flex()
                    .items_center()
                    .overflow_x_scroll()
                    .track_scroll(&scroll)
                    .child(div().flex().items_center().gap(zpx(4.0)).children(strip)),
            )
            .children(overflow.0.then(|| nudge("scripts-dock:tabs-left", false)))
            .children(overflow.1.then(|| nudge("scripts-dock:tabs-right", true)))
            // Overflow is known only after layout, so a change draws once more.
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, _, cx| {
                        if clipped(&follow) != view.read(cx).tabs_overflow {
                            view.update(cx, |_, cx| cx.notify());
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
    }

    /// `RunSplit`: Run or Stop, and the menu that holds Configure.
    fn render_run_split(
        &mut self,
        shared: &Shared,
        main: ScriptKind,
        compact: bool,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let running = shared.running;
        let label = match main {
            ScriptKind::Setup => "Run setup",
            _ => "Run",
        };
        let enabled = running || self.can_run(main, cx);
        let open = self.menu == Menu::Open;
        let run_key = self.run_key(cx);
        let title = match (enabled, compact) {
            (false, _) => Some("No script configured. Use Configure to add one".to_string()),
            (true, true) => Some(format!(
                "{}{}",
                if running { "Stop" } else { label },
                run_key
                    .as_ref()
                    .map(|k| format!(" ({k})"))
                    .unwrap_or_default()
            )),
            (true, false) => None,
        };
        let button = tracked(
            "scripts-dock:run",
            div()
                .id("scripts-dock:run")
                .when_some(title, |el, title| el.tooltip(tip(title)))
                .relative()
                .flex_none()
                .h(zpx(28.0))
                .flex()
                .items_center()
                .gap(zpx(6.0))
                .px(zpx(if compact { 8.0 } else { 12.0 }))
                .rounded_l(zpx(6.0))
                .when(open, |el| el.rounded_bl(zpx(0.0)))
                .border_1()
                .border_color(t.edge)
                .bg(t.panel_2)
                .typed(Type::Ui)
                .font_weight(FontWeight::MEDIUM)
                .text_color(if running { t.bad } else { t.ink })
                .map(|el| {
                    if enabled {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(t.edge.opacity(0.6)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if running {
                                    this.stop(cx);
                                } else {
                                    this.start(main, window, cx);
                                }
                            }))
                    } else {
                        el.opacity(0.5).cursor_not_allowed()
                    }
                })
                .child(if running {
                    div().child(icon(Key::Stop, Size::Xs))
                } else {
                    div().text_color(t.ink_dim).child(icon(Key::Run, Size::Xs))
                })
                .when(!compact, |el| {
                    el.child(if running { "Stop" } else { label })
                        .children(run_key.map(|k| kbd(k, t)))
                }),
        );
        let options = tracked(
            "scripts-dock:options",
            div()
                .id("scripts-dock:options")
                .tooltip(tip("Script options"))
                .relative()
                .flex_none()
                .h(zpx(28.0))
                .px(zpx(6.0))
                .flex()
                .items_center()
                .rounded_r(zpx(6.0))
                .when(open, |el| el.rounded_br(zpx(0.0)))
                .border_1()
                .border_l_0()
                .border_color(t.edge)
                .bg(t.panel_2)
                .text_color(t.ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(t.edge.opacity(0.6)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &MouseDownEvent, _, cx| {
                        this.menu = match this.menu {
                            Menu::Closed(Some(at)) if at == e.position => Menu::Closed(None),
                            Menu::Closed(_) => Menu::Open,
                            Menu::Open => Menu::Closed(None),
                        };
                        cx.notify();
                    }),
                )
                .child(icon(Key::ChevronDown, Size::Xs)),
        );
        let menu = open.then(|| {
            hyprlayer_ui::popover::layer(
                hyprlayer_ui::popover::Layer::Page,
                div()
                    .id("scripts-dock:menu")
                    .absolute()
                    .top_full()
                    .right_0()
                    .min_w_full()
                    .occlude()
                    .overflow_hidden()
                    .rounded_b(zpx(6.0))
                    .border_1()
                    .border_t_0()
                    .border_color(t.edge)
                    .bg(t.panel_2)
                    .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                        this.menu = Menu::Closed(Some(e.position));
                        cx.notify();
                    }))
                    .child(tracked(
                        "scripts-dock:configure",
                        div()
                            .id("scripts-dock:configure")
                            .relative()
                            .w_full()
                            .px(zpx(12.0))
                            .py(zpx(6.0))
                            .typed(Type::Ui)
                            .text_color(t.ink)
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.edge.opacity(0.6)))
                            .on_click(cx.listener(|this, _, window, cx| this.configure(window, cx)))
                            .child("Configure"),
                    )),
            )
        });
        div()
            .relative()
            .flex_none()
            .flex()
            .child(button)
            .child(options)
            .children(menu)
            .into_any_element()
    }

    fn render_idle(
        &self,
        empty: bool,
        bg: gpui::Hsla,
        run_key: Option<String>,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(zpx(12.0))
            .p(zpx(24.0))
            .bg(bg);
        if empty {
            return body
                .child(
                    div()
                        .typed(Type::Body)
                        .text_color(t.ink_dim)
                        .child("No Run script configured for this project."),
                )
                .child(tracked(
                    "scripts-dock:edit-scripts",
                    chip_button("scripts-dock:edit-scripts", t)
                        .px(zpx(12.0))
                        .py(zpx(6.0))
                        .gap(zpx(6.0))
                        .typed(Type::Ui)
                        .on_click(cx.listener(|this, _, window, cx| this.configure(window, cx)))
                        .child("Edit scripts")
                        .child(icon(Key::External, Size::Xs)),
                ))
                .into_any_element();
        }
        body.child(
            div()
                .text_color(t.ink_dim.opacity(0.4))
                .child(icon(Key::Terminal, Size::Lg)),
        )
        .child(tracked(
            "scripts-dock:start-run",
            chip_button("scripts-dock:start-run", t)
                .px(zpx(14.0))
                .py(zpx(8.0))
                .gap(zpx(8.0))
                .typed(Type::Body)
                .font_weight(FontWeight::MEDIUM)
                .on_click(
                    cx.listener(|this, _, window, cx| this.start(ScriptKind::Run, window, cx)),
                )
                .child(div().text_color(t.ink_dim).child(icon(Key::Run, Size::Xs)))
                .child("Start Run")
                .children(run_key.map(|k| kbd(k, t))),
        ))
        .child(
            div()
                .typed(Type::Ui)
                .text_color(t.ink_dim.opacity(0.7))
                .child("Test your changes here."),
        )
        .into_any_element()
    }

    fn render_setup(&self, bg: gpui::Hsla, t: Tokens, cx: &mut Context<Self>) -> AnyElement {
        let status = self.status(ScriptKind::Setup, cx);
        let text = match &status {
            None => "Runs once when this workstream is created.".to_string(),
            Some(s) if s.phase == RunPhase::Running => "Running…".to_string(),
            Some(s) => {
                let outcome = match (s.phase, s.exit_code) {
                    (RunPhase::Passed, _) => "Passed".to_string(),
                    (_, Some(code)) => format!("Failed (exit {code})"),
                    _ => "Failed".to_string(),
                };
                format!("{outcome} · ran {}", crate::format::relative_time(s.at))
            }
        };
        let glyph = status.as_ref().and_then(|s| match s.phase {
            RunPhase::Passed => Some(div().text_color(t.ok).child(icon(Key::Check, Size::Xs))),
            RunPhase::Failed => Some(
                div()
                    .text_color(t.bad_ink)
                    .child(icon(Key::Warning, Size::Xs)),
            ),
            RunPhase::Running => None,
        });
        let loading = self.setup_output.read(cx).last().is_none();
        let output = self
            .has_output(ScriptKind::Setup, cx)
            .then(|| {
                self.outputs
                    .get(&ScriptKind::Setup)
                    .map(|(_, view)| terminal_box(view.clone(), t))
            })
            .flatten();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(bg)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(zpx(6.0))
                    .border_b_1()
                    .border_color(t.edge)
                    .px(zpx(16.0))
                    .py(zpx(8.0))
                    .typed(Type::Ui)
                    .text_color(t.ink_dim)
                    .children(glyph)
                    .child(tracked(
                        "scripts-dock:setup-status",
                        div().relative().child(text),
                    ))
                    .child(tracked(
                        "scripts-dock:setup-configure",
                        div()
                            .id("scripts-dock:setup-configure")
                            .relative()
                            .ml_auto()
                            .h(zpx(24.0))
                            .px(zpx(6.0))
                            .flex()
                            .items_center()
                            .gap(zpx(4.0))
                            .rounded(zpx(4.0))
                            .cursor_pointer()
                            .hover(move |s| s.bg(t.panel_2).text_color(t.ink))
                            .on_click(cx.listener(|this, _, window, cx| this.configure(window, cx)))
                            .child("Configure")
                            .child(icon(Key::External, Size::Xs)),
                    )),
            )
            .child(output.unwrap_or_else(|| {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(zpx(24.0))
                    .typed(Type::Body)
                    .text_color(t.ink_dim.opacity(0.7))
                    .children((!loading).then_some("Setup hasn't run in this session yet."))
            }))
            .into_any_element()
    }
}

impl Render for DockView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shared) = self.scripts.upgrade().map(|s| {
            let s = s.read(cx);
            Shared {
                dock: s.dock.clone(),
                running: s.running(&self.ws),
                port: s.port(&self.ws),
                shell_name: s.shell_name(cx),
            }
        }) else {
            return div().into_any_element();
        };
        let t = tokens(cx);
        let ws = shared.dock.ws(&self.ws);
        let right = shared.dock.position == Position::Right;
        let bg = if right { t.panel } else { t.surface };
        let folded = ws.folded(shared.dock.position);
        let height = shared.dock.body_height();
        let shared = Shared {
            port: self.port(shared.port, cx),
            ..shared
        };
        let body = self.body(&ws, shared.dock.position, cx);
        let run_key = self.run_key(cx);
        let body_el = match body {
            Body::Hidden => None,
            Body::Shell(n) => self
                .shells
                .get(&n)
                .map(|(view, _)| terminal_box(view.clone(), t).into_any_element()),
            Body::Script => self
                .run
                .as_ref()
                .map(|r| terminal_box(r.view.clone(), t).into_any_element()),
            Body::Output => self
                .outputs
                .get(&ScriptKind::Run)
                .map(|(_, view)| terminal_box(view.clone(), t).into_any_element()),
            Body::Idle => {
                let empty = !self.can_run(ScriptKind::Run, cx);
                Some(self.render_idle(empty, bg, run_key, t, cx))
            }
            Body::Setup => Some(self.render_setup(bg, t, cx)),
        };
        let header_height = if right { 36.0 } else { 42.0 };
        let header = self.render_header(&shared, &ws, right, t, cx);
        let resize = (!folded).then(|| {
            let extent = Extent {
                size: height,
                min: HEIGHT_MIN,
                max: HEIGHT_MAX,
                grows: -1.0,
            };
            let this = cx.weak_entity();
            let keyed = move |next, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| {
                    let _ = this.scripts.update(cx, |s, cx| {
                        s.dock.set_height(next);
                        cx.notify();
                    });
                });
            };
            tracked(
                "scripts-dock:resize",
                splitter::keyed("scripts-dock:resize", Axis::Y, extent, keyed, cx)
                    .absolute()
                    .top(zpx(-3.0))
                    .left_0()
                    .right_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            let _ = this.scripts.update(cx, |s, _| {
                                s.resizing = Some((s.dock.body_height(), e.position.y));
                            });
                        }),
                    )
                    .on_drag(Resize, |_, _, _, cx| cx.new(|_| EmptyView)),
            )
        });
        tracked(
            "scripts-dock",
            div()
                .id("scripts-dock")
                .relative()
                .flex_none()
                .flex()
                .flex_col()
                .when(!folded, |el| el.h(zpx(height)))
                .on_drag_move::<Resize>(cx.listener(
                    |this, e: &DragMoveEvent<Resize>, window, cx| {
                        this.resize(e.event.position.y, window, cx)
                    },
                ))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .border_t_1()
                        .border_color(t.edge)
                        .bg(bg)
                        .child(tracked(
                            "scripts-dock:header",
                            div()
                                .relative()
                                .flex_none()
                                .h(zpx(header_height))
                                .child(header),
                        ))
                        .children(body_el.map(|el| {
                            tracked(
                                "scripts-dock:body",
                                div()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .flex_col()
                                    .child(el),
                            )
                        })),
                )
                .children(resize),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{px, size, TestAppContext};

    use hyprlayer_ui::theme;

    use super::*;
    use crate::connection::Connection;
    use crate::io::Io;

    #[gpui::test]
    fn shell_and_output_views_and_focus_run_outside_render(cx: &mut TestAppContext) {
        let _dir = crate::test_support::TempDir::new("hl-scripts-dock-test");
        let paths = _dir.app_paths();
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);

        let (connection, scripts, shell_focus) = cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let shell_focus = cx.focus_handle();
            let scripts = cx.new(|cx| {
                Scripts::new(
                    Dock::default(),
                    WeakEntity::new_invalid(),
                    shell_focus.clone(),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            (connection, scripts, shell_focus)
        });

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let ws = WsDock {
                shown: crate::state::scripts::Shown::Open,
                ..Default::default()
            };
            DockView::new(
                "ws-1".into(),
                "/tmp/proj".into(),
                scripts.downgrade(),
                WeakEntity::new_invalid(),
                shell_focus,
                connection,
                io,
                ws,
                Position::Bottom,
                window,
                cx,
            )
        });

        // Open the dock in Scripts state and add a shell tab via event handler.
        vcx.update(|window, cx| {
            scripts.update(cx, |s, cx| {
                s.dock.ws_mut("ws-1").shown = crate::state::scripts::Shown::Open;
                cx.notify();
            });
            view.update(cx, |v, cx| v.add_shell(window, cx));
        });
        let after_shell_views = view.read_with(vcx, |v, _| v.view_creations);
        let after_shell_focus = view.read_with(vcx, |v, _| v.focus_requests);
        assert!(after_shell_views >= 1);
        assert_eq!(after_shell_focus, 1);

        // Seeding setup output while on a Shell tab must not eagerly create an off-body output view.
        vcx.update(|_, cx| {
            let setup_q = view.read(cx).setup_output.clone();
            setup_q.update(cx, |q, cx| q.seed(Some("setup ok\n".into()), cx));
        });
        assert_eq!(
            view.read_with(vcx, |v, _| v.view_creations),
            after_shell_views
        );

        // Selecting the Setup tab creates its output TerminalView outside render.
        vcx.update(|window, cx| {
            view.update(cx, |v, cx| v.select(DockTab::Setup, window, cx));
        });
        let views_before_render = view.read_with(vcx, |v, _| v.view_creations);
        let focus_before_render = view.read_with(vcx, |v, _| v.focus_requests);
        assert_eq!(views_before_render, after_shell_views + 1);

        // Repeated renders must not create any TerminalView or request focus.
        let viewport = size(px(800.), px(400.));
        vcx.simulate_resize(viewport);
        for _ in 0..5 {
            vcx.refresh().unwrap();
        }
        assert_eq!(
            view.read_with(vcx, |v, _| v.view_creations),
            views_before_render,
            "rendering DockView must not create shell or output TerminalView entities"
        );
        assert_eq!(
            view.read_with(vcx, |v, _| v.focus_requests),
            focus_before_render,
            "rendering DockView must not schedule focus calls"
        );
    }

    #[gpui::test]
    fn scripts_toggle_maximize_and_run_or_stop_do_not_double_lease_scripts(
        cx: &mut TestAppContext,
    ) {
        let _dir = crate::test_support::TempDir::new("hl-scripts-toggle-test");
        let paths = _dir.app_paths();
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);

        let scripts = cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let shell_focus = cx.focus_handle();
            cx.new(|cx| {
                Scripts::new(
                    Dock::default(),
                    WeakEntity::new_invalid(),
                    shell_focus,
                    connection,
                    io,
                    cx,
                )
            })
        });

        let (_, vcx) = cx.add_window_view(|_, _| gpui::Empty);

        // Real entry point: Scripts::toggle from closed -> open -> closed -> open.
        vcx.update(|window, cx| {
            scripts.update(cx, |s, cx| s.toggle("ws-1", "/tmp/proj", window, cx));
        });
        assert!(scripts.read_with(vcx, |s, _| s.dock.ws("ws-1").open()));
        let view = scripts
            .read_with(vcx, |s, _| s.views.get("ws-1").cloned())
            .expect("toggle must create DockView");
        assert!(
            view.read_with(vcx, |v, _| v.view_creations >= 1 && v.focus_requests == 1),
            "opening dock via Scripts::toggle must create shell view and focus it without double lease"
        );

        // Real entry point: close then toggle_maximized unfolds/opens without double lease.
        vcx.update(|window, cx| {
            scripts.update(cx, |s, cx| s.toggle("ws-1", "/tmp/proj", window, cx));
            scripts.update(cx, |s, cx| {
                s.toggle_maximized("ws-1", "/tmp/proj", window, cx)
            });
        });
        assert!(scripts.read_with(vcx, |s, _| s.dock.ws("ws-1").open()));

        // Real entry point: run_or_stop with settings already loaded launches Run without double lease.
        vcx.update(|window, cx| {
            let settings_q = view.read(cx).settings.clone();
            settings_q.update(cx, |q, cx| {
                q.seed(
                    ScriptSettings {
                        setup: String::new(),
                        run: "echo hi".into(),
                        archive: String::new(),
                    },
                    cx,
                );
            });
            scripts.update(cx, |s, cx| s.run_or_stop("ws-1", "/tmp/proj", window, cx));
        });
        assert!(
            view.read_with(vcx, |v, _| v.run.is_some()),
            "Scripts::run_or_stop with loaded settings must launch Run view without double lease"
        );
    }

    #[gpui::test]
    fn dock_settings_invalidates_on_worktree_change_focus_and_reopen(cx: &mut TestAppContext) {
        use crate::connection::{Focused, Notice};
        use hyprlayer_core::models::RuntimeEvent;

        let _dir = crate::test_support::TempDir::new("hl-scripts-refresh-test");
        let paths = _dir.app_paths();
        let config = crate::config::Config::new("test".into(), paths, None).expect("config");
        let io = Io::start();
        let look =
            crate::appearance::look(crate::appearance::ThemeMode::Dark, theme::Mode::Dark, None);

        let (connection, scripts, shell_focus) = cx.update(|cx| {
            gpui_component::init(cx);
            theme::install(look.mode, look.tokens, cx);
            let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
            let shell_focus = cx.focus_handle();
            let scripts = cx.new(|cx| {
                Scripts::new(
                    Dock::default(),
                    WeakEntity::new_invalid(),
                    shell_focus.clone(),
                    connection.clone(),
                    io.clone(),
                    cx,
                )
            });
            (connection, scripts, shell_focus)
        });

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let ws = WsDock {
                shown: crate::state::scripts::Shown::Open,
                ..Default::default()
            };
            DockView::new(
                "ws-1".into(),
                "/tmp/proj".into(),
                scripts.downgrade(),
                WeakEntity::new_invalid(),
                shell_focus,
                connection.clone(),
                io,
                ws,
                Position::Bottom,
                window,
                cx,
            )
        });

        let settings_q = view.read_with(vcx, |v, _| v.settings.clone());

        // 1. WorktreeChanged (e.g. another client's set_scripts writing .hyprlayer/settings.toml)
        //    must invalidate the cached settings query.
        vcx.update(|_, cx| {
            settings_q.update(cx, |q, cx| q.seed(ScriptSettings::default(), cx));
        });
        assert!(settings_q.read_with(vcx, |q, _| q.settled()));
        vcx.update(|_, cx| {
            connection.update(cx, |_, cx| {
                cx.emit(Notice::Runtime(Arc::new(RuntimeEvent::WorktreeChanged {
                    workstream_id: "ws-main".into(),
                })));
            });
        });
        assert!(
            !settings_q.read_with(vcx, |q, _| q.settled()),
            "WorktreeChanged must invalidate dock script settings"
        );

        // 2. Window focus must invalidate the cached settings query.
        vcx.update(|_, cx| {
            settings_q.update(cx, |q, cx| q.seed(ScriptSettings::default(), cx));
        });
        assert!(settings_q.read_with(vcx, |q, _| q.settled()));
        vcx.update(|_, cx| {
            connection.update(cx, |_, cx| cx.emit(Focused));
        });
        assert!(
            !settings_q.read_with(vcx, |q, _| q.settled()),
            "window focus must invalidate dock script settings"
        );

        // 3. Reopening the dock must refresh cached settings.
        vcx.update(|_, cx| {
            settings_q.update(cx, |q, cx| q.seed(ScriptSettings::default(), cx));
        });
        assert!(settings_q.read_with(vcx, |q, _| q.settled()));
        vcx.update(|window, cx| {
            let ws = WsDock {
                shown: crate::state::scripts::Shown::Open,
                ..Default::default()
            };
            view.update(cx, |v, cx| v.shown(&ws, Position::Bottom, window, cx));
        });
        assert!(
            !settings_q.read_with(vcx, |q, _| q.settled()),
            "opening the dock must refresh cached script settings"
        );
    }
}
