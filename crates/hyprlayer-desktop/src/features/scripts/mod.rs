//! The terminal and scripts dock (`ScriptDock.tsx`, `scriptsStore.ts`): Setup and Run with their
//! output, the workstream's shells, under the page or in a right column, and its status bar button.

mod dock;
pub use crate::state::scripts as state;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, StatefulInteractiveElement as _, Styled as _,
    Subscription, WeakEntity, Window,
};
use hyprlayer_client::client::RpcClient;
use hyprlayer_core::models::RuntimeEvent;
use hyprlayer_models::{RunPhase, ScriptKind};
use hyprlayer_ui::icon::{icon, Key, Size};
use hyprlayer_ui::scale::zpx;
use hyprlayer_ui::theme::tokens;
use hyprlayer_ui::track::tracked;
use serde_json::{json, Value};

use crate::connection::{Connection, Notice};
use crate::io::Io;
use crate::keymap::{ScriptsRun, TerminalOpen, TerminalToggleFullscreen};
use crate::navigation::Navigation;
use crate::query::{fetch, Query};
use dock::DockView;
use state::{Dock, DockTab, Position};

pub struct Scripts {
    pub dock: Dock,
    /// Workstreams whose Run is up, with the port it printed.
    running: BTreeMap<String, Option<u16>>,
    views: HashMap<String, Entity<DockView>>,
    shell_name: Entity<Query<(), String>>,
    nav: WeakEntity<Navigation>,
    /// The shell's own focus, which a hidden terminal hands back.
    shell_focus: FocusHandle,
    connection: Entity<Connection>,
    io: Io,
    /// The height and pointer y a resize drag started from.
    resizing: Option<(f32, Pixels)>,
    /// The workstream and position the dock last mounted at.
    mounted: Option<(String, Position)>,
    _subscriptions: Vec<Subscription>,
}

impl Scripts {
    pub fn new(
        dock: Dock,
        nav: WeakEntity<Navigation>,
        shell_focus: FocusHandle,
        connection: Entity<Connection>,
        io: Io,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell_name = {
            let (connection, io) = (connection.clone(), io.clone());
            let read = fetch(|c: Arc<RpcClient>, ()| async move { c.default_shell_name().await });
            cx.new(|cx| Query::new((), &[], read, connection, io, cx))
        };
        let subscriptions = vec![
            cx.subscribe(&connection, |this, _, notice: &Notice, cx| match notice {
                Notice::Connected | Notice::EventsMissed => this.hydrate(cx),
                Notice::Runtime(event) => this.follow(event, cx),
                Notice::Lost => {}
            }),
            cx.observe(&shell_name, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            dock,
            running: BTreeMap::new(),
            views: HashMap::new(),
            shell_name,
            nav,
            shell_focus,
            connection,
            io,
            resizing: None,
            mounted: None,
            _subscriptions: subscriptions,
        };
        this.hydrate(cx);
        this
    }

    /// `hydrateRunning`: the server's list, keeping any port already heard.
    fn hydrate(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let listed = self
            .io
            .spawn(async move { client.list_running_scripts().await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(ids)) = listed.await {
                let _ = this.update(cx, |this, cx| {
                    this.running = ids
                        .into_iter()
                        .map(|id| {
                            let port = this.running.get(&id).copied().flatten();
                            (id, port)
                        })
                        .collect();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// `scriptRunBridge`: a Run's phase and port as the server reports them.
    fn follow(&mut self, event: &RuntimeEvent, cx: &mut Context<Self>) {
        if let RuntimeEvent::ScriptRunChanged {
            workstream_id,
            kind: ScriptKind::Run,
            phase,
            port,
            ..
        } = event
        {
            match phase {
                RunPhase::Running => self.running.insert(workstream_id.clone(), *port),
                RunPhase::Passed | RunPhase::Failed => self.running.remove(workstream_id),
            };
            cx.notify();
        }
    }

    pub fn running(&self, ws: &str) -> bool {
        self.running.contains_key(ws)
    }

    fn port(&self, ws: &str) -> Option<u16> {
        self.running.get(ws).copied().flatten()
    }

    fn shell_name(&self, cx: &App) -> String {
        self.shell_name
            .read(cx)
            .last()
            .cloned()
            .unwrap_or_else(|| "shell".into())
    }

    fn view(
        &mut self,
        ws: &str,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DockView> {
        if let Some(view) = self.views.get(ws) {
            return view.clone();
        }
        let (scripts, nav) = (cx.weak_entity(), self.nav.clone());
        let (connection, io) = (self.connection.clone(), self.io.clone());
        let (ws, project, focus) = (
            ws.to_string(),
            project.to_string(),
            self.shell_focus.clone(),
        );
        let initial_ws = self.dock.ws(&ws);
        let initial_position = self.dock.position;
        let view = cx.new(|cx| {
            DockView::new(
                ws.clone(),
                project,
                scripts,
                nav,
                focus,
                connection,
                io,
                initial_ws,
                initial_position,
                window,
                cx,
            )
        });
        self.views.insert(ws, view.clone());
        view
    }

    /// The aside hid `ws`'s right dock, and a terminal in it hands focus back to the shell.
    pub fn release_focus(&self, ws: &str, window: &mut Window, cx: &mut App) {
        if let Some(view) = self.views.get(ws) {
            view.update(cx, |v, cx| v.release_focus(window, cx));
        }
    }

    /// Drops the docks of workstreams no longer listed.
    pub fn retain(&mut self, live: &HashSet<String>) {
        self.views.retain(|ws, _| live.contains(ws));
    }

    /// Pushes freshly loaded or saved project scripts into every open dock for `project`.
    pub fn set_settings(
        &self,
        project: &str,
        scripts: hyprlayer_core::repo_settings::ScriptSettings,
        cx: &mut App,
    ) {
        for view in self.views.values() {
            if view.read(cx).project() == project {
                view.update(cx, |v, cx| v.set_settings(scripts.clone(), cx));
            }
        }
    }

    /// Pauses queries for workstream script docks that aren't currently visible.
    pub fn sync_visibility(&mut self, active_ws: Option<&str>, cx: &mut Context<Self>) {
        let position = self.dock.position;
        for (ws, view) in &self.views {
            let state = self.dock.ws(ws);
            let visible = active_ws == Some(ws.as_str()) && state.open() && !state.folded(position);
            view.update(cx, |v, cx| v.set_visible(visible, cx));
        }
    }

    /// The dock shows on the right of `ws`'s aside.
    pub fn right_dock(&self, ws: &str) -> bool {
        self.dock.position == Position::Right && self.dock.ws(ws).open()
    }

    /// The shown workstream's dock while it is open.
    fn mount(
        &mut self,
        ws: &str,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let key = self
            .dock
            .ws(ws)
            .open()
            .then(|| (ws.to_string(), self.dock.position));
        let changed = key != self.mounted;
        let fresh = key.is_some() && changed;
        self.mounted = key.clone();
        if changed {
            self.sync_visibility(key.as_ref().map(|(w, _)| w.as_str()), cx);
        }
        key.map(|_| {
            let state = self.dock.ws(ws);
            let position = self.dock.position;
            let view = self.view(ws, project, window, cx);
            if fresh {
                let visible = state.open() && !state.folded(position);
                view.update(cx, |v, cx| {
                    v.set_visible(visible, cx);
                    v.sync_views_for(&state, position, window, cx);
                    v.restart_strip();
                });
            }
            view.into_any_element()
        })
    }

    pub fn update_ws(
        &mut self,
        ws: &str,
        f: impl FnOnce(&mut state::WsDock),
        cx: &mut Context<Self>,
    ) {
        f(self.dock.ws_mut(ws));
        cx.notify();
    }

    /// `terminal.open` and the bar's button.
    pub fn toggle(&mut self, ws: &str, project: &str, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.view(ws, project, window, cx);
        self.dock.ws_mut(ws).toggle();
        let state = self.dock.ws(ws);
        let position = self.dock.position;
        view.update(cx, |v, cx| v.shown(&state, position, window, cx));
        cx.notify();
    }

    /// `scripts.run`: stops a Run that is up, or opens the dock on Run and starts it.
    pub fn run_or_stop(
        &mut self,
        ws: &str,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running(ws) {
            self.stop(ws, cx);
            return;
        }
        self.dock.ws_mut(ws).select(DockTab::Run);
        let state = self.dock.ws(ws);
        let position = self.dock.position;
        let view = self.view(ws, project, window, cx);
        view.update(cx, |v, cx| {
            v.set_visible(true, cx);
            v.request_run(&state, position, window, cx);
        });
        cx.notify();
    }

    pub fn stop(&mut self, ws: &str, cx: &mut Context<Self>) {
        let Some(client) = self.connection.read(cx).client() else {
            return;
        };
        let ws = ws.to_string();
        let stopped = self.io.spawn(async move { client.script_stop(ws).await });
        let nav = self.nav.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Err(e)) = stopped.await {
                let _ = nav.update(cx, |n, cx| n.fail(&e.into(), cx));
            }
        })
        .detach();
    }

    pub fn toggle_maximized(
        &mut self,
        ws: &str,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.view(ws, project, window, cx);
        let before = self.dock.ws(ws);
        let hidden = !before.open() || before.folded(self.dock.position);
        self.dock.toggle_maximized(ws);
        // Only a dock this opens or unfolds takes focus, as only that remounts in `ScriptDock`.
        if hidden && self.dock.size == state::Size::Maximized {
            let state = self.dock.ws(ws);
            let position = self.dock.position;
            view.update(cx, |v, cx| v.shown(&state, position, window, cx));
        }
        cx.notify();
    }

    pub fn dump(&self, ws: Option<&str>, cx: &App) -> Value {
        let dock = ws.map(|ws| match self.views.get(ws) {
            Some(view) => view.read(cx).dump(&self.dock, self.running(ws), cx),
            None => dock::state_dump(&self.dock.ws(ws), self.running(ws)),
        });
        json!({
            "position": self.dock.position,
            "height": self.dock.height,
            "maximized": self.dock.size == state::Size::Maximized,
            "running": !self.running.is_empty(),
            "dock": dock,
            "views": self.views.keys().collect::<std::collections::BTreeSet<_>>(),
        })
    }
}

impl Navigation {
    /// `scriptsActiveWs`: the shown workstream, or on the board the expanded Lead's, once listed.
    pub(crate) fn scripts_workstream(&self, cx: &App) -> Option<String> {
        self.route.item().map(str::to_string).or_else(|| {
            self.lead_main_workstream(cx)
                .filter(|ws| self.workstream(ws, cx).is_some())
        })
    }

    fn dock_target(&self, cx: &App) -> Option<(String, String)> {
        let ws = self.scripts_workstream(cx)?;
        let project = self.workstream(&ws, cx)?.item.project_path;
        Some((ws, project))
    }

    pub fn on_terminal_open(
        &mut self,
        _: &TerminalOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_scripts_dock(window, cx);
    }

    /// `toggleScriptsDock`: a right dock lives in the changes aside, so a hidden aside opens with it.
    fn toggle_scripts_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ws, project)) = self.dock_target(cx) else {
            return;
        };
        let (open, right) = {
            let s = self.scripts.read(cx);
            (s.dock.ws(&ws).open(), s.dock.position == Position::Right)
        };
        // The board has no changes aside to reveal; its Lead's right dock draws on its own.
        let reveal = right && self.state.changes_hidden && self.route.item().is_some();
        if !(open && reveal) {
            self.scripts
                .update(cx, |s, cx| s.toggle(&ws, &project, window, cx));
        }
        if reveal {
            crate::features::changes::toggle(self, window, cx);
        }
    }

    /// `ProjectCommands` binds it on a workstream's page only, never over the board.
    pub fn on_scripts_run(&mut self, _: &ScriptsRun, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((ws, project)) = self.route.item().and_then(|_| self.dock_target(cx)) {
            self.scripts
                .update(cx, |s, cx| s.run_or_stop(&ws, &project, window, cx));
        }
    }

    pub fn on_dock_full_height(
        &mut self,
        _: &TerminalToggleFullscreen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((ws, project)) = self.dock_target(cx) {
            self.scripts
                .update(cx, |s, cx| s.toggle_maximized(&ws, &project, window, cx));
        }
    }

    /// The panes with the dock under them, beside the changes aside, which holds the dock at
    /// its foot when it sits right (and hides it with itself, as `rightDock && showAside`).
    pub fn with_scripts_dock(
        &mut self,
        ws: &str,
        panes: AnyElement,
        aside: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = self.docked_aside_width();
        let (dock, position) = self.mount_scripts_dock(ws, window, cx);
        let (bottom, right) = match position {
            Position::Bottom => (dock, None),
            Position::Right => (None, dock),
        };
        let t = tokens(cx);
        let checks = right
            .is_some()
            .then(|| crate::features::changes::checks(self, true, cx))
            .flatten();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0().flex().child(panes))
                    .children(bottom),
            )
            .children(aside.map(move |aside| {
                match right {
                    None => aside,
                    Some(dock) => tracked(
                        "scripts-aside",
                        div()
                            .flex_none()
                            .w(zpx(width))
                            .h_full()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(div().flex_1().min_h_0().flex().child(aside))
                            .child(
                                div()
                                    .flex_none()
                                    .border_l_1()
                                    .border_color(t.edge)
                                    .bg(t.panel)
                                    .child(dock),
                            )
                            .children(checks),
                    )
                    .into_any_element(),
                }
            }))
            .into_any_element()
    }

    fn mount_scripts_dock(
        &mut self,
        ws: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, Position) {
        let project = self
            .workstream(ws, cx)
            .map(|w| w.item.project_path)
            .unwrap_or_default();
        self.scripts.update(cx, |s, cx| {
            (s.mount(ws, &project, window, cx), s.dock.position)
        })
    }

    /// The expanded Lead's dock on the board, which has no changes aside: under the board, or
    /// at the foot of an aside-wide column on its right.
    pub fn with_board_scripts_dock(
        &mut self,
        ws: &str,
        page: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = self.docked_aside_width();
        let (dock, position) = self.mount_scripts_dock(ws, window, cx);
        let t = tokens(cx);
        let column = div().size_full().flex().overflow_hidden();
        let page = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(page);
        match (dock, position) {
            (None, _) => column.child(page),
            (Some(dock), Position::Bottom) => column.flex_col().child(page).child(dock),
            (Some(dock), Position::Right) => column.child(page).child(tracked(
                "scripts-aside",
                div()
                    .flex_none()
                    .w(zpx(width))
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .overflow_hidden()
                    .border_l_1()
                    .border_color(t.edge)
                    .bg(t.panel)
                    .child(dock),
            )),
        }
        .into_any_element()
    }

    /// `ScriptsDockButton`, for `scriptsActiveWs`.
    pub fn scripts_button(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ws = self.scripts_workstream(cx)?;
        let s = self.scripts.read(cx);
        let (open, running) = (s.dock.ws(&ws).open(), !s.running.is_empty());
        let t = tokens(cx);
        let dot = running.then(|| {
            tracked(
                "scripts-button:running",
                div()
                    .absolute()
                    .top(zpx(2.0))
                    .right(zpx(2.0))
                    .size(zpx(6.0))
                    .rounded_full()
                    // `--color-ship` is the implement tone.
                    .bg(t.stages.implement),
            )
        });
        Some(
            tracked(
                "scripts-button",
                div()
                    .id("scripts-button")
                    .relative()
                    .flex_none()
                    .w(zpx(26.0))
                    .h(zpx(24.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(zpx(3.0))
                    .cursor_pointer()
                    .text_color(t.ink_dim)
                    .hover(move |s| s.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .when(open, |el| el.bg(t.edge.opacity(0.6)).text_color(t.ink))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.toggle_scripts_dock(window, cx)),
                    )
                    .child(icon(Key::Console, Size::Sm))
                    .children(dot),
            )
            .into_any_element(),
        )
    }
}

impl From<ScriptKind> for DockTab {
    fn from(kind: ScriptKind) -> Self {
        match kind {
            ScriptKind::Setup => Self::Setup,
            ScriptKind::Run | ScriptKind::Archive => Self::Run,
        }
    }
}
