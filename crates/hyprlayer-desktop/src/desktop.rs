//! The root view: the navigation shell with sessions as its `session` tabs, the hosts layer above
//! it (which blocks while the first connect fails), and the state dump the drive bridge and the
//! E2E tier read.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
};
use gpui_component::WindowExt as _;
use hyprlayer_core::omarchy::OmarchyStatus;
use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_models::PtyAgent;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::popover::PopupsUnderModals;
use hyprlayer_ui::theme::{self, rgb_hex, tokens, Mode};
use hyprlayer_ui::track::{Anchors, Tracker};
use hyprlayer_ui::type_scale::{set_text_scale, Type, Typed as _};
use serde_json::{json, Value};

use crate::appearance::{self, Look};
use crate::config::Config;
use crate::connection::{Connection, Focused, Status};
use crate::events::Topic;
use crate::features::hosts::{Hosts, HostsLayer};
use crate::features::onboarding::{self, Onboarding};
use crate::features::session::drafts::Drafts;
use crate::features::session::kept::Kept;
use crate::features::session::live;
use crate::features::session::model::Watch;
use crate::features::session::tab::{SessionTab, SessionTabs};
use crate::features::tour::Tour;
use crate::features::{terminal, web};
use crate::io::Io;
use crate::keymap::{Dismiss, HelpResumeTour, HelpTour, HelpWhatsNew};
use crate::navigation::toast::Composers;
use crate::navigation::{AppearanceChanged, NavEvent, Navigation, Route};
use crate::omarchy;
use crate::query::{fetch, Fetch, Query};
use crate::services::Services;
use crate::settings_store::Settings;
use crate::state::ClientState;
use crate::tabs::kinds;
use crate::tabs::tree::SESSION;
use crate::update::Updates;

/// Setup is state, not derived: it opens on a missing CLI config and stays up until closed.
pub enum Setup {
    Hidden,
    Shown(Entity<Onboarding>, Subscription),
}

pub struct Desktop {
    pub connection: Entity<Connection>,
    pub workstreams: Entity<Query<(), Vec<WorkstreamView>>>,
    pub sessions: Entity<Query<(), Vec<ActiveSession>>>,
    pub ptys: Entity<Query<(), Vec<PtyAgent>>>,
    pub navigation: Entity<Navigation>,
    pub hosts: Entity<Hosts>,
    hosts_layer: Entity<HostsLayer>,
    pub watch: Entity<Watch>,
    /// The whole bootstrap: the CLI config's state, the binaries, the projects, the settings.
    pub bootstrap: Entity<Query<(), BootstrapResult>>,
    pub tour: Entity<Tour>,
    pub setup: Setup,
    /// Closed once this launch, it doesn't open on its own again (`onboardingState.ts`).
    setup_dismissed: bool,
    setup_gate: bool,
    services: Services,
    /// The OS appearance, which `system` follows.
    os: Mode,
    /// Every window draw renders the root, so an idle window's count stands still.
    renders: u64,
    popups: PopupsUnderModals,
    /// The zoom the macOS traffic lights were last placed for.
    #[cfg(target_os = "macos")]
    lights_zoom: f32,
    /// The drive bridge's type specimen, shown in place of the page for parity captures.
    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
    pub specimen: bool,
    _subscriptions: Vec<Subscription>,
    _omarchy_watch: Option<Task<()>>,
}

/// One list's rows as (tracker key, label).
type Rows = Vec<(String, String)>;

fn list<T: Send + 'static>(
    topics: &'static [Topic],
    read: Fetch<(), T>,
    connection: &Entity<Connection>,
    io: &Io,
    cx: &mut Context<Desktop>,
) -> Entity<Query<(), T>> {
    let (connection, io) = (connection.clone(), io.clone());
    cx.new(|cx| Query::new((), topics, read, connection, io, cx))
}

impl Desktop {
    #[cfg(feature = "perf-probe")]
    pub(crate) fn perf_services(&self) -> Services {
        self.services.clone()
    }

    pub fn new(config: Config, io: Io, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let os = Mode::from_appearance(window.appearance());
        let omarchy_dir = config.omarchy.clone();
        let host = config.target.profile_id();
        let mut store = ClientState::load(&config.paths.config, &host, io.clone());
        let mut look_as = store.appearance();
        let status = omarchy_dir.as_deref().map(omarchy::read);
        if let Some(status) = &status {
            look_as.follow_omarchy(status);
            store.save_appearance(&look_as);
        }
        let omarchy = status.and_then(|s| s.theme);
        let look = appearance::look(look_as.theme, os, omarchy.as_ref());
        look_as.apply_fonts();
        theme::install(look.mode, look.tokens, cx);
        set_text_scale(look_as.text_size.scale());
        terminal::set_font_size(look_as.terminal_font_size, cx);
        let config_dir = config.paths.config.clone();
        let release = config.release.clone();
        let updates = {
            let (cfg, paths, memory, io) = (
                config.updates.clone(),
                config.paths.clone(),
                store.updates(),
                io.clone(),
            );
            cx.new(|cx| Updates::new(cfg, &paths, memory, io, cx))
        };
        let setup_gate = config.setup_gate;
        let drafts = cx.new(|_| Drafts::load(&config_dir, io.clone()));
        let kept = cx.new(|_| Kept::load(&config_dir, io.clone()));
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let bootstrap = list(
            &[Topic::Bootstrap, Topic::Settings],
            fetch(|c, ()| async move { c.get_bootstrap().await }),
            &connection,
            &io,
            cx,
        );
        let workstreams = list(
            &[Topic::Workstreams],
            fetch(|c, ()| async move { c.list_all_workstreams().await }),
            &connection,
            &io,
            cx,
        );
        // react-query's 30s staleTime on Tauri's list: rows whose worktree no watch covers catch up
        // when the window is back from a terminal.
        workstreams.update(cx, |q, cx| {
            q.reread_on_focus(|_| std::time::Duration::from_secs(30), cx)
        });
        let sessions = list(
            &[Topic::ActiveSessions, Topic::Workstreams],
            fetch(|c, ()| async move { c.list_active_sessions().await }),
            &connection,
            &io,
            cx,
        );
        sessions.update(cx, |query, _| {
            query.set_patch(|rows, event| crate::services::patch_glance(rows, event))
        });
        let ptys = list(
            &[Topic::PtyAgents, Topic::Workstreams],
            fetch(|c, ()| async move { c.list_pty_agents(None).await }),
            &connection,
            &io,
            cx,
        );
        let settings = {
            let (bootstrap, connection, io) = (bootstrap.clone(), connection.clone(), io.clone());
            cx.new(|cx| Settings::new(bootstrap, connection, io, cx))
        };
        let services = crate::services::Services::new(
            connection.clone(),
            io.clone(),
            bootstrap.clone(),
            workstreams.clone(),
            sessions.clone(),
            ptys.clone(),
            settings,
        );
        cx.set_global(services.clone());
        crate::features::review::register_lifecycle(services.clone(), &config_dir, &host, &io, cx);
        crate::features::goals::register(services.clone(), cx);
        let navigation = cx.new(|cx| {
            let (w, s) = (workstreams.clone(), sessions.clone());
            let mut nav = Navigation::new(services.clone(), w, s, store, updates, window, cx);
            nav.omarchy = omarchy;
            nav
        });
        let hosts = navigation.read(cx).hosts.clone();
        let hosts_layer = cx.new(|cx| HostsLayer::new(hosts.clone(), window, cx));
        let watch = cx.new(|cx| Watch::new(connection.clone(), io.clone(), cx));
        cx.set_global(live::Restorer {
            connection: connection.clone(),
            io: io.clone(),
            watch: watch.clone(),
            kept: kept.clone(),
        });
        let tabs = SessionTabs::new(
            connection.clone(),
            io.clone(),
            sessions.clone(),
            workstreams.clone(),
            watch.clone(),
            drafts.clone(),
            navigation.downgrade(),
            navigation.read(cx).leads.clone(),
        );
        kinds::register(SESSION, tabs, cx);
        crate::features::session_extras::register(
            connection.clone(),
            io.clone(),
            navigation.downgrade(),
            cx,
        );
        terminal::register(connection.clone(), io.clone(), cx);
        web::register(cx);
        let tour = cx.new(|cx| {
            let (n, c, b) = (navigation.clone(), connection.clone(), bootstrap.clone());
            Tour::new(&config_dir, release, &io, n, c, b, cx)
        });
        navigation.update(cx, |n, _| n.tour = Some(tour.downgrade()));
        crate::notifications::set_window_active(window.is_window_active(), cx);
        let subscriptions = vec![
            // A quit runs no destructors, so a save still waiting would be lost.
            cx.on_app_quit(move |_, cx| {
                drafts.read(cx).flush();
                kept.read(cx).flush();
                async {}
            }),
            cx.observe(&connection, |_, _, cx| cx.notify()),
            cx.subscribe(&navigation, |this, _, _: &AppearanceChanged, cx| {
                this.restyle(cx)
            }),
            cx.observe_in(&bootstrap, window, |this, _, window, cx| {
                this.follow_bootstrap(window, cx)
            }),
            cx.subscribe_in(
                &navigation,
                window,
                |this, _, event: &NavEvent, window, cx| {
                    if matches!(event, NavEvent::OpenSetup) {
                        this.open_setup(window, cx);
                    }
                },
            ),
            cx.observe_window_appearance(window, |this, window, cx| {
                let os = Mode::from_appearance(window.appearance());
                if os != this.os {
                    this.os = os;
                    this.restyle(cx);
                }
            }),
            // The user coming back is the strongest signal a retry is worth making (`reconnect.ts`).
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                crate::notifications::set_window_active(active, cx);
                if active {
                    crate::notify::window_focused();
                    crate::idle::wake_caret(cx);
                }
                this.connection.update(cx, |c, cx| {
                    c.set_foreground(active);
                    if active {
                        c.connect(cx);
                        cx.emit(Focused);
                    }
                });
            }),
        ];
        let omarchy_watch = omarchy_dir.map(|dir| {
            let mut statuses = omarchy::watch(dir, &io);
            cx.spawn(async move |this, cx| {
                while let Some(status) = statuses.recv().await {
                    if this.update(cx, |this, cx| this.follow(status, cx)).is_err() {
                        return;
                    }
                }
            })
        });
        // Every close, the platform's button or a window manager's, asks as a quit does.
        window.on_window_should_close(cx, |_, cx| {
            crate::features::system::request_quit(cx);
            false
        });
        connection.update(cx, |c, cx| c.connect(cx));
        Self {
            connection,
            workstreams,
            sessions,
            ptys,
            navigation,
            hosts,
            hosts_layer,
            os,
            watch,
            bootstrap,
            tour,
            setup: Setup::Hidden,
            setup_dismissed: false,
            setup_gate,
            services,
            renders: 0,
            popups: PopupsUnderModals::default(),
            #[cfg(target_os = "macos")]
            lights_zoom: 1.0,
            #[cfg(any(debug_assertions, feature = "drive-bridge"))]
            specimen: false,
            _subscriptions: subscriptions,
            _omarchy_watch: omarchy_watch,
        }
    }

    /// How deep the modal layers stack, for `PopupsUnderModals`: whether a gpui-component dialog or
    /// sheet is up (a dialog stacked on one is counted by `dialog::open`), quit, the Navigation
    /// overlay, and each of the hosts layer's layers.
    fn modals(&self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let (dialog, sheet) = (window.has_active_dialog(cx), window.has_active_sheet(cx));
        let nav = self.navigation.read(cx);
        let up = [
            dialog,
            sheet,
            nav.system.read(cx).quitting(),
            nav.overlay.is_some(),
        ]
        .into_iter()
        .filter(|up| *up)
        .count();
        up + self.hosts_layer.read(cx).depth(cx)
    }

    /// A live read of a missing CLI config opens setup, unless it was closed this launch.
    fn follow_bootstrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.bootstrap.read(cx).current(cx).map(|b| &b.config);
        let ready = matches!(config, Some(ConfigSummary::Ready { .. }));
        let missing = matches!(config, Some(ConfigSummary::Missing { .. }));
        if config.is_some() {
            self.navigation.update(cx, |n, cx| {
                if n.setup_required == ready {
                    n.setup_required = !ready;
                    cx.notify();
                }
            });
        }
        if missing
            && self.setup_gate
            && !self.setup_dismissed
            && matches!(self.setup, Setup::Hidden)
        {
            self.open_setup(window, cx);
        }
        #[cfg(feature = "perf-probe")]
        cx.notify();
    }

    /// Always from step 1, as the webview's route mounts it fresh.
    pub fn open_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (services, bootstrap) = (self.services.clone(), self.bootstrap.clone());
        let wizard = cx.new(|cx| Onboarding::new(services, bootstrap, window, cx));
        let closed = cx.subscribe_in(
            &wizard,
            window,
            |this, _, _: &onboarding::Close, window, cx| this.close_setup(window, cx),
        );
        self.setup = Setup::Shown(wizard, closed);
        self.tour.update(cx, |t, cx| t.set_suspended(true, cx));
        cx.notify();
    }

    /// Every way out lands on Home, as `Onboarding.tsx` navigates to `/`.
    fn close_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setup = Setup::Hidden;
        self.setup_dismissed = true;
        self.navigation.update(cx, |n, cx| n.go(Route::Home, cx));
        // The wizard held focus; without it the shell's chords and Help reach nothing.
        let shell = self.navigation.focus_handle(cx);
        window.focus(&shell, cx);
        self.tour.update(cx, |t, cx| t.set_suspended(false, cx));
        cx.notify();
    }

    fn look(&self, cx: &App) -> Look {
        let nav = self.navigation.read(cx);
        appearance::look(nav.appearance.theme, self.os, nav.omarchy.as_ref())
    }

    /// The only applier: the window's tokens, the text size and the server's terminal colours.
    fn restyle(&mut self, cx: &mut Context<Self>) {
        let look = self.look(cx);
        let appearance = &self.navigation.read(cx).appearance;
        appearance.apply_fonts();
        theme::install(look.mode, look.tokens, cx);
        let appearance = &self.navigation.read(cx).appearance;
        set_text_scale(appearance.text_size.scale());
        terminal::set_font_size(appearance.terminal_font_size, cx);
        self.connection
            .update(cx, |c, cx| c.set_terminal(look.terminal, cx));
        cx.notify();
    }

    /// `refreshOmarchyTheme`.
    fn follow(&mut self, status: OmarchyStatus, cx: &mut Context<Self>) {
        self.navigation.update(cx, |n, cx| {
            n.set_appearance(|a| a.follow_omarchy(&status), cx);
            n.omarchy = match (status.installed, status.theme) {
                (false, _) => None,
                // A palette that fails to parse, often mid-write, keeps the last one.
                (true, None) => n.omarchy.take(),
                (true, Some(theme)) => Some(theme),
            };
        });
        self.restyle(cx);
    }

    fn project_rows(&self, cx: &App) -> Option<Rows> {
        let projects = &self.bootstrap.read(cx).current(cx)?.projects;
        Some(
            projects
                .iter()
                .map(|p| (p.path.clone(), p.mapped_name.clone()))
                .collect(),
        )
    }

    fn workstream_rows(&self, cx: &App) -> Option<Rows> {
        let workstreams = self.workstreams.read(cx).current(cx)?;
        Some(
            workstreams
                .iter()
                .map(|w| (w.item.id.clone(), w.item.title.clone()))
                .collect(),
        )
    }

    fn session_rows(&self, cx: &App) -> Option<Rows> {
        let sessions = self.sessions.read(cx).current(cx)?;
        Some(
            sessions
                .iter()
                .map(|a| {
                    let label = format!("{} · {}", a.workstream.title, a.session.stage.as_str());
                    (a.session.id.clone(), label)
                })
                .collect(),
        )
    }

    /// The session tab shown in the focused pane.
    pub fn session_tab(&self, cx: &App) -> Option<Entity<SessionTab>> {
        let nav = self.navigation.read(cx);
        SessionTab::of(&nav.active_view()?)
    }

    /// What the drive bridge's `state` op returns. A list is `null` unless it was read on the
    /// live connection, so a lost link never reports stale rows as current.
    pub fn dump(&self, cx: &App) -> Value {
        let conn = self.connection.read(cx);
        let connection = match conn.status() {
            Status::Connecting => json!({ "state": "connecting" }),
            Status::Connected { outdated } => json!({ "state": "connected", "outdated": outdated }),
            Status::Lost { error } => json!({
                "state": "lost",
                "code": error.as_ref().map(|e| &e.code),
                "message": error.as_ref().map(|e| &e.message),
            }),
            Status::Blocked { title, error } => {
                json!({ "state": "blocked", "title": title, "code": error.code, "message": error.message })
            }
        };
        let rows = |rows: Option<Rows>| {
            rows.map(|rows| {
                rows.into_iter()
                    .map(|(key, label)| json!({ "key": key, "label": label }))
                    .collect::<Vec<_>>()
            })
        };
        let painted: Vec<SharedString> = Tracker::ids(cx).into_iter().map(|(id, _)| id).collect();
        let look_as = &self.navigation.read(cx).appearance;
        let t = tokens(cx);
        json!({
            "target": conn.target().name(),
            "connection": connection,
            "attempting": conn.attempting(),
            "connects": conn.connects(),
            "gaps": conn.gaps(),
            "transcriptSync": conn.transcript_sync(),
            "lists": {
                "projects": rows(self.project_rows(cx)),
                "workstreams": rows(self.workstream_rows(cx)),
                "sessions": rows(self.session_rows(cx)),
            },
            "fetches": {
                "projects": self.bootstrap.read(cx).fetches(),
                "workstreams": self.workstreams.read(cx).fetches(),
                "sessions": self.sessions.read(cx).fetches(),
            },
            "session": self.session_tab(cx).map(|tab| tab.read(cx).dump(cx)),
            "extras": crate::features::session_extras::dump(self, cx),
            "watches": self.watch.read(cx).sends(),
            "painted": painted,
            "renders": self.renders,
            "caretBlinks": !gpui_component::Theme::global(cx).cursor_blink.is_steady(),
            "effects": crate::effects::dump(cx),
            "shell": self.navigation.read(cx).dump(cx),
            "tour": self.tour.read(cx).dump(cx),
            "updates": self.navigation.read(cx).updates.read(cx).dump(),
            "setup": match &self.setup {
                Setup::Shown(wizard, _) => wizard.read(cx).dump(cx),
                Setup::Hidden => Value::Null,
            },
            "hosts": {
                "model": self.hosts.read(cx).dump(cx),
                "layer": self.hosts_layer.read(cx).dump(cx),
            },
            "theme": {
                "mode": if gpui_component::Theme::global(cx).is_dark() { "dark" } else { "light" },
                "omarchy": self.navigation.read(cx).omarchy.as_ref().map(|t| &t.name),
                "choice": look_as.theme.id(),
                "explicit": look_as.explicit,
                "resolved": self.look(cx).resolved,
                "surface": rgb_hex(t.surface),
                "panel": rgb_hex(t.panel),
                "ink": rgb_hex(t.ink),
                "accent": rgb_hex(t.accent),
                "titleBar": rgb_hex(gpui_component::Theme::global(cx).colors.title_bar),
            },
            "zoom": {
                "level": look_as.zoom,
                "factor": look_as.zoom_factor(),
                "remSize": f32::from(look_as.rem_size()),
                "textSize": look_as.text_size,
                "terminalFontSize": look_as.terminal_font_size,
            },
        })
    }
}

fn root(t: hyprlayer_ui::theme::Tokens) -> gpui::Div {
    div()
        .size_full()
        .relative()
        .flex()
        .flex_col()
        .bg(t.surface)
        .text_color(t.ink)
        .typed(Type::Body)
        .child(crate::idle::caret_watch())
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        #[cfg(feature = "perf-probe")]
        crate::perf::rendered(
            window,
            self.project_rows(cx).is_some_and(|rows| !rows.is_empty()),
        );
        Tracker::clear(cx);
        Composers::clear(cx);
        let modals = self.modals(window, cx);
        self.popups.frame(modals, window, cx);
        let appearance = &self.navigation.read(cx).appearance;
        window.set_rem_size(appearance.rem_size());
        // Only macOS lets a window move the platform's buttons.
        #[cfg(target_os = "macos")]
        {
            let zoom = appearance.zoom_factor();
            if zoom != self.lights_zoom {
                self.lights_zoom = zoom;
                window.set_traffic_light_position(crate::shell::traffic_lights(zoom));
            }
        }
        let t = tokens(cx);
        // The shell draws its own title bar; the type specimen gets a bare one.
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        if self.specimen {
            Anchors::begin(cx, false);
            return root(t)
                .child(
                    gpui_component::TitleBar::new()
                        .on_close_window(|_, _, cx| crate::features::system::request_quit(cx)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(crate::drive::specimen(t)),
                )
                .child(self.hosts_layer.clone());
        }
        let blocked = matches!(self.connection.read(cx).status(), Status::Blocked { .. });
        // Setup replaces the shell: none of its commands, and no tour, while it shows.
        let shell = !blocked && matches!(self.setup, Setup::Hidden);
        let tour_active = shell && self.tour.read(cx).active_step();
        Anchors::begin(cx, tour_active);
        let tour = shell.then(|| self.tour.clone());
        let body = match &self.setup {
            Setup::Shown(wizard, _) => wizard.clone().into_any_element(),
            Setup::Hidden => self.navigation.clone().into_any_element(),
        };
        root(t)
            // Esc pauses a running step before the shell's Dismiss sees it.
            .when(shell, |el| {
                el.capture_action(cx.listener(|this, _: &Dismiss, _, cx| {
                    if this.tour.read(cx).active_step() {
                        this.tour.update(cx, |t, cx| t.pause(cx));
                        cx.stop_propagation();
                    }
                }))
                .on_action(cx.listener(|this, _: &HelpTour, _, cx| {
                    this.tour.update(cx, |t, cx| t.take_the_tour(cx))
                }))
                .on_action(cx.listener(|this, _: &HelpWhatsNew, _, cx| {
                    this.tour.update(cx, |t, cx| t.show_whats_new(cx))
                }))
                .on_action(cx.listener(|this, _: &HelpResumeTour, _, cx| {
                    this.tour.update(cx, |t, cx| t.resume(cx))
                }))
            })
            .child(body)
            .child(self.hosts_layer.clone())
            .children(tour)
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;

    use super::*;

    #[test]
    fn desktop_dump_reports_painted_ids_in_debug_builds() {
        let dir = std::env::temp_dir().join(format!(
            "hyprlayer-desktop-dump-test-{}",
            uuid::Uuid::new_v4()
        ));
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = Config::new(
            "ai.brightblock.hyprlayer.unit".into(),
            paths,
            Some(Target::LocalProfile(dir.join("absent"))),
        )
        .expect("prepare test profile");
        let io = Io::start();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        cx.update(crate::shell::init);
        let mut desktop = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| Desktop::new(config, io, window, cx));
            desktop = Some(view.clone());
            Root::new(view, window, cx)
        });
        let desktop = desktop.expect("window built desktop");
        cx.run_until_parked();
        let _ = cx.update_window(window.into(), |_, window, cx| window.draw(cx));

        let dump = cx.read(|cx| desktop.read(cx).dump(cx));
        let painted: Vec<&str> = dump["painted"]
            .as_array()
            .expect("painted is an array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            dump["renders"].as_u64().unwrap_or(0) >= 1,
            "expected at least one render: {dump}"
        );
        assert!(
            !painted.is_empty(),
            "expected tracked elements in Desktop::dump painted list"
        );
        assert!(
            painted.contains(&"status"),
            "expected status bar button in painted ids: {painted:?}"
        );
        cx.read(|cx| {
            assert!(Tracker::find(cx, "status").is_some());
            assert!(!Anchors::active(cx));
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn boot_and_reconnect_rpc_counts_are_deduplicated() {
        use std::collections::BTreeMap;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        use hyprlayer_core::settings::AppSettings;
        use hyprlayer_proto::frame::Frame;
        use hyprlayer_proto::{Features, Outcome, WireError, PROTOCOL_VERSION};
        use hyprlayer_server::rpc::{AnnouncedClient, Request, Response};
        use hyprlayer_server::socket::Listener;
        use hyprlayer_server::transport::{parse_control, Control, FrameReader, FrameWriter};

        let dir = std::env::temp_dir().join(format!(
            "hyprlayer-desktop-rpc-count-{}",
            uuid::Uuid::new_v4()
        ));
        let server_dir = dir.join("server");
        std::fs::create_dir_all(&server_dir).unwrap();
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let io = Io::start();
        let counts: Arc<Mutex<Vec<BTreeMap<String, usize>>>> = Arc::default();
        let drop_conn = Arc::new(tokio::sync::Notify::new());
        let drop_conn_srv = drop_conn.clone();
        let counts_srv = counts.clone();
        let server_dir_srv = server_dir.clone();
        let _server = io.handle().spawn(async move {
            let mut listener = Listener::bind(&server_dir_srv).expect("bind mock socket");
            for conn_idx in 0..2 {
                let Ok(stream) = listener.accept().await else {
                    break;
                };
                let (rd, wr) = tokio::io::split(stream);
                let mut reader = FrameReader::new(rd);
                let mut writer = FrameWriter::new(wr);
                let _ = reader.next_control().await;
                let _ = writer
                    .write_control(&Control::Hello {
                        protocol_version: PROTOCOL_VERSION,
                        build: Some("test".into()),
                        version: Some(hyprlayer_client::server_version::SERVER_VERSION.into()),
                        features: Features::ALL.names(),
                        stream_window: None,
                    })
                    .await;
                let mut map: BTreeMap<String, usize> = BTreeMap::new();
                counts_srv.lock().unwrap().push(BTreeMap::new());
                loop {
                    tokio::select! {
                        _ = drop_conn_srv.notified(), if conn_idx == 0 => {
                            break;
                        }
                        frame = reader.next_frame() => {
                            let Ok(Some(Frame::Control(line))) = frame else {
                                break;
                            };
                            if let Ok(Control::Request { id, body }) = parse_control(&line) {
                                let cmd = body.command().to_string();
                                *map.entry(cmd).or_default() += 1;
                                counts_srv.lock().unwrap()[conn_idx] = map.clone();
                                let outcome = match body {
                                    Request::WorktreeRoot {} => Outcome::Ok(Response::WorktreeRoot("/tmp".into())),
                                    Request::SetEnvOverlay { .. } => Outcome::Ok(Response::SetEnvOverlay(())),
                                    Request::TerminalTheme { .. } => Outcome::Ok(Response::TerminalTheme(())),
                                    Request::AnnounceClient { .. } => Outcome::Ok(Response::AnnounceClient(AnnouncedClient { features: vec![] })),
                                    Request::GetBootstrap {} => Outcome::Ok(Response::GetBootstrap(BootstrapResult {
                                        config: ConfigSummary::Ready {
                                            path: "/tmp/config.json".into(),
                                            user: "tester".into(),
                                            backend_kind: "git".into(),
                                            configured: true,
                                        },
                                        projects: vec![],
                                        binaries: vec![],
                                        settings: AppSettings::default(),
                                        default_repos_root: "/tmp".into(),
                                    })),
                                    Request::GetAppSettings {} => Outcome::Ok(Response::GetAppSettings(AppSettings::default())),
                                    Request::ListAllWorkstreams {} => Outcome::Ok(Response::ListAllWorkstreams(vec![])),
                                    Request::ListActiveSessions {} => Outcome::Ok(Response::ListActiveSessions(vec![])),
                                    Request::ListPtyAgents { .. } => Outcome::Ok(Response::ListPtyAgents(vec![])),
                                    _ => Outcome::Err(WireError::protocol("unhandled in mock")),
                                };
                                let _ = writer.write_control(&Control::Response { id, outcome }).await;
                            }
                        }
                    }
                }
            }
        });
        std::thread::sleep(Duration::from_millis(50));

        let config = Config::new(
            "ai.brightblock.hyprlayer.unit".into(),
            paths,
            Some(Target::LocalProfile(server_dir)),
        )
        .expect("prepare test profile");
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        cx.update(crate::shell::init);
        let mut desktop = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| Desktop::new(config, io.clone(), window, cx));
            desktop = Some(view.clone());
            Root::new(view, window, cx)
        });
        let desktop = desktop.expect("window built desktop");

        let wait_settled = |cx: &mut TestAppContext, want_connects: u64| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                cx.run_until_parked();
                let _ = cx.update_window(window.into(), |_, window, cx| window.draw(cx));
                let settled = cx.read(|cx| {
                    let d = desktop.read(cx);
                    d.connection.read(cx).connects() >= want_connects
                        && d.bootstrap.read(cx).settled()
                        && d.workstreams.read(cx).settled()
                        && d.sessions.read(cx).settled()
                        && d.ptys.read(cx).settled()
                });
                if settled {
                    std::thread::sleep(Duration::from_millis(100));
                    cx.run_until_parked();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("timed out waiting for connects >= {want_connects}");
        };

        wait_settled(&mut cx, 1);
        drop_conn.notify_one();
        wait_settled(&mut cx, 2);

        let snapshot = counts.lock().unwrap().clone();
        assert_eq!(snapshot.len(), 2, "expected boot + reconnect: {snapshot:?}");
        for (idx, map) in snapshot.iter().enumerate() {
            assert_eq!(
                map.get("get_bootstrap").copied(),
                Some(1),
                "conn {idx}: {map:?}"
            );
            assert_eq!(
                map.get("get_app_settings").copied(),
                None,
                "conn {idx}: {map:?}"
            );
            assert_eq!(
                map.get("list_all_workstreams").copied(),
                Some(1),
                "conn {idx}: {map:?}"
            );
            assert_eq!(
                map.get("list_active_sessions").copied(),
                Some(1),
                "conn {idx}: {map:?}"
            );
            assert_eq!(
                map.get("list_pty_agents").copied(),
                Some(1),
                "conn {idx}: {map:?}"
            );
        }

        // Shared probes and WeakEntity-keyed workstream sessions deduplicate across callers.
        cx.update(|cx| {
            let services = cx.global::<Services>().clone();
            assert_eq!(services.claude_probe(cx), services.claude_probe(cx));
            assert_eq!(services.codex_probe(cx), services.codex_probe(cx));
            assert_eq!(services.opencode_catalog(cx), services.opencode_catalog(cx));
            let s1 = services.workstream_sessions("ws-1", cx);
            let s2 = services.workstream_sessions("ws-1", cx);
            assert_eq!(s1, s2);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }
}
