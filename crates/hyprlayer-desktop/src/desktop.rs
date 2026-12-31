//! The root view: the navigation shell with sessions as its `session` tabs, the hosts layer above
//! it (which blocks while the first connect fails), and the state dump the drive bridge and the
//! E2E tier read.

use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task, Window,
    WindowControlArea, deferred, div,
};
use gpui_component::{ActiveTheme as _, WindowExt as _};
use hyprlayer_client::setup::{AutoOpenConfig, AutoOpenStatus, SetupStart, should_auto_open};
use hyprlayer_core::omarchy::{OmarchyStatus, OmarchyTheme};
use hyprlayer_core::runtime::projects::{BootstrapResult, ConfigSummary};
use hyprlayer_core::runtime::sessions::ActiveSession;
use hyprlayer_core::runtime::setup::SetupStatus;
use hyprlayer_models::PtyAgent;
use hyprlayer_server::rpc::WorkstreamView;
use hyprlayer_ui::popover::PopupsUnderModals;
use hyprlayer_ui::theme::{self, Mode, rgb_hex, tokens};
use hyprlayer_ui::track::{Anchors, Tracker};
use hyprlayer_ui::type_scale::{Type, Typed as _, set_text_scale};
use serde_json::{Value, json};

use crate::appearance::{self, Look, ThemeMode};
use crate::config::Config;
use crate::connection::{Connection, Focused, Status};
use crate::events::Topic;
use crate::features::hosts::{Hosts, HostsLayer};
use crate::features::onboarding::{self, Onboarding};
use crate::features::session::drafts::{Drafts, SavedDrafts};
use crate::features::session::kept::Kept;
use crate::features::session::live;
use crate::features::session::model::Watch;
use crate::features::session::tab::{SessionTab, SessionTabs};
use crate::features::terminal;
use crate::features::tour::Tour;
use crate::io::Io;
use crate::keymap::{Dismiss, HelpResumeTour, HelpTour, HelpWhatsNew};
use crate::navigation::toast::Composers;
use crate::navigation::{AppearanceChanged, NavEvent, Navigation, Route};
use crate::omarchy;
use crate::query::{Fetch, Query, fetch};
use crate::services::Services;
use crate::settings_store::Settings;
use crate::state::ClientState;
use crate::tabs::kinds;
use crate::tabs::tree::SESSION;
use crate::update::Updates;

/// Setup is state, not derived: it opens on a missing CLI config and stays up until closed.
pub enum Setup {
    Hidden,
    Opening {
        wizard: Entity<Onboarding>,
        subscriptions: Subscription,
        opener: Opener,
    },
    Shown(Entity<Onboarding>, Subscription),
}

pub enum Opener {
    Launch,
    User { from: Route },
}

const CONNECT_WAIT: Duration = Duration::from_secs(3);
const SETUP_WAIT: Duration = Duration::from_secs(10);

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
    pub setup_status: Entity<Query<(), Option<SetupStatus>>>,
    pub tour: Entity<Tour>,
    pub setup: Setup,
    setup_gate_decided: bool,
    setup_gate: bool,
    connect_waited: bool,
    setup_deadline: Option<Task<()>>,
    services: Services,
    /// The OS appearance, which `system` follows.
    os: Mode,
    /// Every window draw renders the root, so an idle window's count stands still.
    renders: u64,
    popups: PopupsUnderModals,
    scrim: ModalScrim,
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
        let store = ClientState::load(&config.paths.config, &host, io.clone());
        let look_as = store.appearance();
        let omarchy = omarchy_dir
            .as_deref()
            .map(omarchy::read)
            .and_then(|s| s.theme);
        let look = appearance::look(
            look_as.theme,
            look_as.volt_tone,
            look_as.critters,
            os,
            omarchy.as_ref(),
        );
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
        cx.set_global(SavedDrafts(drafts.clone()));
        let kept = cx.new(|_| Kept::load(&config_dir, io.clone()));
        let connection = cx.new(|cx| Connection::new(config, io.clone(), look.terminal, cx));
        let bootstrap = list(
            &[Topic::Bootstrap, Topic::Settings],
            fetch(|c, ()| async move { c.get_bootstrap().await }),
            &connection,
            &io,
            cx,
        );
        let setup_status = list(
            &[Topic::Bootstrap, Topic::Binaries, Topic::Settings],
            fetch(|c, ()| async move {
                if !c.server_features().setup_status {
                    return Ok(None);
                }
                // server-compat: gated on setup_status
                c.get_setup_status().await.map(Some)
            }),
            &connection,
            &io,
            cx,
        );
        setup_status.update(cx, |q, cx| {
            q.reread_on_focus(|_| std::time::Duration::from_secs(30), cx)
        });
        let workstreams = list(
            &[Topic::Workstreams],
            fetch(|c, ()| async move { c.list_all_workstreams().await }),
            &connection,
            &io,
            cx,
        );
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
        let merge_lines = {
            let (connection, io, bootstrap) = (connection.clone(), io.clone(), bootstrap.clone());
            cx.new(|cx| crate::state::merge_line::MergeLines::new(connection, io, bootstrap, cx))
        };
        let host_stats = {
            let (connection, io, visible) = (connection.clone(), io.clone(), window.is_visible());
            cx.new(|cx| crate::host_stats::HostStatsFeed::new(connection, io, visible, cx))
        };
        let services = crate::services::Services::new(
            connection.clone(),
            io.clone(),
            bootstrap.clone(),
            setup_status.clone(),
            workstreams.clone(),
            sessions.clone(),
            ptys.clone(),
            settings,
            merge_lines,
            host_stats.clone(),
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
        navigation.update(cx, |n, cx| n.drop_unknown_tabs(cx));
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
            cx.observe(&connection, |this, _, cx| {
                this.start_setup_deadline(cx);
                this.sync_home(cx);
                cx.notify();
            }),
            cx.subscribe(&navigation, |this, _, _: &AppearanceChanged, cx| {
                this.restyle(cx)
            }),
            cx.observe_in(&bootstrap, window, |this, _, window, cx| {
                this.follow_bootstrap(window, cx)
            }),
            cx.observe_in(&setup_status, window, |this, _, window, cx| {
                this.follow_setup_gate(window, cx)
            }),
            cx.observe_in(&navigation, window, |this, _, window, cx| {
                if !this.setup_gate_decided && this.user_moved_on(window, cx) {
                    this.setup_gate_decided = true;
                    this.sync_home(cx);
                }
                if this.left_opening(window, cx) {
                    this.drop_opening(cx);
                }
            }),
            cx.subscribe_in(
                &navigation,
                window,
                |this, _, event: &NavEvent, window, cx| {
                    if let NavEvent::OpenSetup(start) = event {
                        this.open_setup(*start, window, cx);
                    }
                },
            ),
            cx.observe_window_appearance(window, |this, window, cx| {
                let os = Mode::from_appearance(window.appearance());
                this.apply_os_appearance(os, cx);
            }),
            window.observe_window_visibility(move |visibility, _, cx| {
                host_stats.update(cx, |h, cx| {
                    h.set_window_visible(visibility.is_visible(), cx)
                });
            }),
            // The user coming back is the strongest signal a retry is worth making (`reconnect.ts`).
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                crate::notifications::set_window_active(active, cx);
                if active {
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
        let dashboard = navigation.read(cx).dashboard.clone();
        dashboard.update(cx, |d, cx| d.hold_for_setup(setup_gate, cx));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONNECT_WAIT).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                this.connect_waited = true;
                this.sync_home(cx);
            });
        })
        .detach();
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
            setup_status,
            tour,
            setup: Setup::Hidden,
            setup_gate_decided: false,
            setup_gate,
            connect_waited: false,
            setup_deadline: None,
            services,
            renders: 0,
            popups: PopupsUnderModals::default(),
            scrim: ModalScrim::default(),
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

    fn follow_bootstrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.bootstrap.read(cx).current(cx).map(|b| &b.config);
        let ready = matches!(config, Some(ConfigSummary::Ready { .. }));
        if config.is_some() {
            self.navigation.update(cx, |n, cx| {
                if n.setup_required == ready {
                    n.setup_required = !ready;
                    cx.notify();
                }
            });
        }
        self.follow_setup_gate(window, cx);
        #[cfg(feature = "perf-probe")]
        cx.notify();
    }

    fn user_moved_on(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.connection.read(cx).client().is_none() {
            return false;
        }
        if window.has_active_dialog(cx) || window.has_active_sheet(cx) {
            return true;
        }
        let nav = self.navigation.read(cx);
        nav.route != Route::Home || nav.system.read(cx).quitting() || nav.overlay.is_some()
    }

    fn left_opening(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match &self.setup {
            Setup::Opening {
                opener: Opener::Launch,
                ..
            } => self.user_moved_on(window, cx),
            Setup::Opening {
                opener: Opener::User { from },
                ..
            } => self.navigation.read(cx).route != *from,
            Setup::Hidden | Setup::Shown(..) => false,
        }
    }

    fn drop_opening(&mut self, cx: &mut Context<Self>) {
        self.setup = Setup::Hidden;
        self.tour.update(cx, |t, cx| t.set_suspended(false, cx));
        self.sync_home(cx);
        cx.notify();
    }

    fn start_setup_deadline(&mut self, cx: &mut Context<Self>) {
        if self.setup_deadline.is_some() || self.connection.read(cx).client().is_none() {
            return;
        }
        self.setup_deadline = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETUP_WAIT).await;
            let _ = this.update(cx, |this, cx| {
                this.setup_gate_decided = true;
                if matches!(
                    this.setup,
                    Setup::Opening {
                        opener: Opener::Launch,
                        ..
                    }
                ) {
                    this.drop_opening(cx);
                }
                this.sync_home(cx);
            });
        }));
    }

    fn sync_home(&self, cx: &mut Context<Self>) {
        let held = match &self.setup {
            Setup::Opening {
                opener: Opener::Launch,
                ..
            } => true,
            Setup::Shown(..) => false,
            Setup::Hidden | Setup::Opening { .. } => {
                let connection = self.connection.read(cx);
                let reachable = connection.client().is_some()
                    || (connection.starting() && !self.connect_waited);
                let failed = self.bootstrap.read(cx).error().is_some();
                self.setup_gate && !self.setup_gate_decided && reachable && !failed
            }
        };
        let dashboard = self.navigation.read(cx).dashboard.clone();
        dashboard.update(cx, |d, cx| d.hold_for_setup(held, cx));
    }

    fn follow_setup_gate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.decide_setup_gate(window, cx);
        self.sync_home(cx);
    }

    fn decide_setup_gate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.setup_gate || self.setup_gate_decided || !matches!(self.setup, Setup::Hidden) {
            return;
        }
        if self.user_moved_on(window, cx) {
            self.setup_gate_decided = true;
            return;
        }
        let Some(boot) = self.bootstrap.read(cx).current(cx) else {
            return;
        };
        let config = match &boot.config {
            ConfigSummary::Missing { .. } => AutoOpenConfig::Missing,
            ConfigSummary::Error { .. } => AutoOpenConfig::Error,
            ConfigSummary::Ready { .. } => AutoOpenConfig::Ready,
        };
        let has_projects = !boot.projects.is_empty();
        if (config == AutoOpenConfig::Ready && has_projects) || config == AutoOpenConfig::Error {
            self.setup_gate_decided = true;
            return;
        }
        let supports = self
            .connection
            .read(cx)
            .client()
            .map(|c| c.server_features().setup_status);
        let status_query = self.setup_status.read(cx);
        let status = match supports {
            None => return,
            Some(false) => AutoOpenStatus::Unsupported,
            Some(true) if status_query.error().is_some() => return,
            Some(true) => match status_query.current(cx) {
                Some(Some(status)) => AutoOpenStatus::Ready(status),
                Some(None) => AutoOpenStatus::Unsupported,
                None => return,
            },
        };
        let open = should_auto_open(config, has_projects, status);
        let read = match status {
            AutoOpenStatus::Ready(status) => Some(status.clone()),
            AutoOpenStatus::Unsupported | AutoOpenStatus::Unavailable => None,
        };
        self.setup_gate_decided = true;
        if open {
            self.show_setup(SetupStart::Unfinished, read, Opener::Launch, window, cx);
        }
    }

    pub fn open_setup(&mut self, start: SetupStart, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.navigation.read(cx).route.clone();
        self.show_setup(start, None, Opener::User { from }, window, cx);
    }

    fn show_setup(
        &mut self,
        start: SetupStart,
        read: Option<SetupStatus>,
        opener: Opener,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.setup_gate_decided = true;
        let (services, hosts, nav) = (
            self.services.clone(),
            self.hosts.clone(),
            self.navigation.downgrade(),
        );
        let wizard = cx.new(|cx| Onboarding::new(start, read, services, hosts, nav, window, cx));
        let closed = cx.subscribe_in(
            &wizard,
            window,
            |this, _, _: &onboarding::Close, window, cx| this.close_setup(window, cx),
        );
        let ready = cx.observe_in(&wizard, window, |this, _, window, cx| {
            this.show_ready_setup(window, cx)
        });
        self.setup = Setup::Opening {
            wizard,
            subscriptions: Subscription::join(closed, ready),
            opener,
        };
        self.tour.update(cx, |t, cx| t.set_suspended(true, cx));
        self.show_ready_setup(window, cx);
        cx.notify();
    }

    fn show_ready_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.left_opening(window, cx) {
            return self.drop_opening(cx);
        }
        self.setup = match std::mem::replace(&mut self.setup, Setup::Hidden) {
            Setup::Opening {
                wizard,
                subscriptions,
                opener,
            } if wizard.read(cx).settled()
                || (wizard.read(cx).slow() && matches!(opener, Opener::User { .. })) =>
            {
                let focus = wizard.focus_handle(cx);
                window.defer(cx, move |window, cx| focus.focus(window, cx));
                cx.notify();
                Setup::Shown(wizard, subscriptions)
            }
            other => other,
        };
        self.sync_home(cx);
    }

    /// Every way out lands on Home, as `Onboarding.tsx` navigates to `/`.
    fn close_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setup = Setup::Hidden;
        self.setup_gate_decided = true;
        self.sync_home(cx);
        self.setup_status.update(cx, |q, cx| q.invalidate(cx));
        self.navigation.update(cx, |n, cx| n.go(Route::Home, cx));
        // The wizard held focus; without it the shell's chords and Help reach nothing.
        let shell = self.navigation.focus_handle(cx);
        window.focus(&shell, cx);
        self.tour.update(cx, |t, cx| t.set_suspended(false, cx));
        cx.notify();
    }

    fn look(&self, cx: &App) -> Look {
        let nav = self.navigation.read(cx);
        appearance::look(
            nav.appearance.theme,
            nav.appearance.volt_tone,
            nav.appearance.critters,
            self.os,
            nav.omarchy.as_ref(),
        )
    }

    fn apply_os_appearance(&mut self, os: Mode, cx: &mut Context<Self>) {
        if self.os == os {
            return;
        }
        self.os = os;
        let mut follows_os = false;
        self.navigation.update(cx, |n, cx| {
            n.os = os;
            follows_os = n.appearance.follows_os(n.omarchy.is_some());
            let showing_appearance = n.route == Route::Settings
                && n.settings_view.as_ref().is_some_and(|v| {
                    v.read(cx).section == crate::navigation::SettingsSection::Appearance
                });
            if !follows_os && showing_appearance {
                cx.notify();
            }
        });
        if follows_os {
            self.restyle(cx);
        }
    }

    #[cfg(any(debug_assertions, feature = "drive-bridge", feature = "render-capture"))]
    pub fn set_os_appearance(&mut self, os: Mode, cx: &mut Context<Self>) {
        self.apply_os_appearance(os, cx);
    }

    #[cfg(feature = "render-capture")]
    pub fn install_tokens_for_capture(
        &mut self,
        mode: Mode,
        tokens: hyprlayer_ui::theme::Tokens,
        cx: &mut Context<Self>,
    ) {
        theme::install(mode, tokens, cx);
        cx.notify();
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

    fn follow(&mut self, status: OmarchyStatus, cx: &mut Context<Self>) {
        let mut active_omarchy = false;
        let mut changed = false;
        self.navigation.update(cx, |n, cx| {
            let next = match (status.installed, status.theme) {
                (false, _) => None,
                (true, None) => return,
                (true, Some(theme)) => Some(theme),
            };
            if same_omarchy(n.omarchy.as_ref(), next.as_ref()) {
                return;
            }
            changed = true;
            active_omarchy = n.appearance.theme == ThemeMode::Omarchy;
            let showing_theme_list = n.quick_settings.read(cx).shown(cx)
                || (n.route == Route::Settings
                    && n.settings_view.as_ref().is_some_and(|v| {
                        v.read(cx).section == crate::navigation::SettingsSection::Appearance
                    }));
            n.omarchy = next;
            if active_omarchy || showing_theme_list {
                cx.notify();
            }
        });
        if changed && active_omarchy {
            self.restyle(cx);
        }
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
                "remedy": error.as_ref().and_then(|e| e.remedy.as_ref()),
            }),
            Status::Blocked { title, error } => json!({
                "state": "blocked",
                "title": title,
                "code": error.code,
                "message": error.message,
                "remedy": error.remedy,
            }),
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
            "imageCache": crate::features::session::transcript::image_cache_dump(cx),
            "extras": crate::features::session_extras::dump(self, cx),
            "watches": self.watch.read(cx).sends(),
            "painted": painted,
            "spinners": Tracker::spinners(cx),
            "renders": self.renders,
            "caretBlinks": !gpui_component::Theme::global(cx).cursor_blink.is_steady(),
            "effects": crate::effects::dump(cx),
            "shell": self.navigation.read(cx).dump(cx),
            "tour": self.tour.read(cx).dump(cx),
            "updates": self.navigation.read(cx).updates.read(cx).dump(),
            "setup": match &self.setup {
                Setup::Shown(wizard, _) => wizard.read(cx).dump(cx),
                Setup::Opening { .. } | Setup::Hidden => Value::Null,
            },
            "hosts": {
                "model": self.hosts.read(cx).dump(cx),
                "layer": self.hosts_layer.read(cx).dump(cx),
            },
            "theme": {
                "mode": if gpui_component::Theme::global(cx).is_dark() { "dark" } else { "light" },
                "omarchy": self.navigation.read(cx).omarchy.as_ref().map(|t| &t.name),
                "choice": look_as.theme.id(),
                "voltTone": look_as.volt_tone.id(),
                "explicit": look_as.explicit,
                "resolved": self.look(cx).resolved,
                "surface": rgb_hex(t.surface),
                "panel": rgb_hex(t.panel),
                "ink": rgb_hex(t.ink),
                "accent": rgb_hex(t.accent),
                "titleBar": rgb_hex(gpui_component::Theme::global(cx).colors.title_bar),
            },
            "critters": {
                "choice": look_as.critters.id(),
                "set": self.look(cx).critters.id(),
                "reduceMotion": cx.reduce_motion(),
                "cache": hyprlayer_ui::critter::cache_dump(cx),
            },
            "zoom": {
                "level": look_as.zoom,
                "shown": look_as.zoom_level(),
                "fits": (0..=crate::appearance::ZOOM_LEVELS).filter(|l| look_as.fits & 1 << l != 0).collect::<Vec<_>>(),
                "factor": look_as.zoom_factor(),
                "remSize": f32::from(look_as.rem_size()),
                "textSize": look_as.text_size,
                "terminalFontSize": look_as.terminal_font_size,
            },
        })
    }
}

fn same_omarchy(a: Option<&OmarchyTheme>, b: Option<&OmarchyTheme>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.name == b.name
                && a.mode == b.mode
                && a.tokens.len() == b.tokens.len()
                && a.tokens
                    .iter()
                    .zip(&b.tokens)
                    .all(|(x, y)| x.name == y.name && x.value == y.value)
        }
        _ => false,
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
        #[cfg(any(debug_assertions, feature = "drive-bridge"))]
        {
            let conn = self.connection.read(cx);
            let connected = matches!(conn.status(), Status::Connected { .. });
            let tt = conn.terminal_theme();
            let term_bg = format!(
                "#{:02x}{:02x}{:02x}",
                tt.background.0, tt.background.1, tt.background.2
            );
            let term_fg = format!(
                "#{:02x}{:02x}{:02x}",
                tt.foreground.0, tt.foreground.1, tt.foreground.2
            );
            let choice = self.navigation.read(cx).appearance.theme.id();
            let resolved = self.look(cx).resolved;
            let has_bootstrap = self.bootstrap.read(cx).current(cx).is_some();
            theme::begin_frame_theme(
                theme::FrameContext {
                    frame: self.renders,
                    choice,
                    resolved,
                    connected,
                    has_bootstrap,
                    terminal_bg: term_bg,
                    terminal_fg: term_fg,
                },
                cx,
            );
        }
        #[cfg(feature = "perf-probe")]
        crate::perf::rendered(
            window,
            self.project_rows(cx).is_some_and(|rows| !rows.is_empty()),
        );
        Tracker::clear(cx);
        Composers::clear(cx);
        let modals = self.modals(window, cx);
        self.popups.frame(modals, window, cx);
        // The frame, not the window: on Linux the window's bounds take in the frame's shadow.
        let sides = gpui_component::window_paddings(window);
        let frame = window.viewport_size();
        let fits = crate::appearance::fitting_levels(
            f32::from(frame.width - sides.left - sides.right),
            f32::from(frame.height - sides.top - sides.bottom),
        );
        if self.navigation.read(cx).appearance.fits != fits {
            self.navigation
                .update(cx, |n, cx| n.set_zoom_fits(fits, cx));
        }
        let (rem_size, zoom) = {
            let appearance = &self.navigation.read(cx).appearance;
            (appearance.rem_size(), appearance.zoom_factor())
        };
        window.set_rem_size(rem_size);
        let keep_scifi = self.look(cx).critters == hyprlayer_ui::critter::Set::SciFi;
        hyprlayer_ui::critter::sync_cache(keep_scifi, window, cx);
        // Only macOS lets a window move the platform's buttons.
        #[cfg(target_os = "macos")]
        {
            if zoom != self.lights_zoom {
                self.lights_zoom = zoom;
                window.set_traffic_light_position(crate::shell::traffic_lights(zoom));
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = zoom;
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
        let tour = shell.then(|| {
            let over_dialog = self.tour.read(cx).over_dialog();
            let el = self.tour.clone();
            if over_dialog {
                gpui::deferred(el)
                    .with_priority(hyprlayer_ui::popover::TOUR_DIALOG_LAYER)
                    .into_any_element()
            } else {
                el.into_any_element()
            }
        });
        let body = match &self.setup {
            Setup::Shown(wizard, _) => wizard.clone().into_any_element(),
            Setup::Opening { .. } | Setup::Hidden => self.navigation.clone().into_any_element(),
        };
        let practice = shell && self.navigation.read(cx).in_practice(cx);
        root(t)
            .when(shell, |el| {
                el.capture_action(cx.listener(|this, _: &Dismiss, _, cx| {
                    if this.tour.read(cx).active_step() {
                        let board = this.navigation.read(cx).board.clone();
                        if board.read(cx).is_dragging() {
                            board.update(cx, |b, cx| b.cancel_drag(cx));
                            cx.stop_propagation();
                            return;
                        }
                        if board.read(cx).context_menu_open() {
                            return;
                        }
                        if this.navigation.read(cx).status_open {
                            this.navigation.update(cx, |n, cx| {
                                n.status_open = false;
                                cx.notify();
                            });
                            cx.stop_propagation();
                            return;
                        }
                        let topmost = this.navigation.update(cx, |n, cx| n.tour_is_topmost(cx));
                        if topmost {
                            this.tour.update(cx, |t, cx| t.pause(cx));
                            cx.stop_propagation();
                        }
                    }
                }))
                .when(!practice, |el| {
                    el.on_action(cx.listener(|this, _: &HelpTour, _, cx| {
                        this.tour.update(cx, |t, cx| t.take_the_tour(cx))
                    }))
                    .on_action(cx.listener(|this, _: &HelpWhatsNew, _, cx| {
                        this.tour.update(cx, |t, cx| t.show_whats_new(cx))
                    }))
                    .on_action(cx.listener(
                        |this, _: &HelpResumeTour, _, cx| {
                            this.tour.update(cx, |t, cx| t.resume(cx))
                        },
                    ))
                })
            })
            .child(body)
            .child(self.hosts_layer.clone())
            .children(tour)
            .children(self.render_modal_scrim(window, cx))
    }
}

const DIALOG_SCRIM_LAYER: usize = 9;

#[derive(Clone, Copy, Default)]
enum ScrimPhase {
    #[default]
    Hidden,
    Shown,
    Fade {
        from: f32,
        target: f32,
        started_at: Instant,
        duration: Duration,
    },
}

impl ScrimPhase {
    fn fade(from: f32, target: f32, now: Instant, duration: Duration) -> (Self, f32) {
        match duration.is_zero() {
            true if target >= 1.0 => (Self::Shown, 1.0),
            true => (Self::Hidden, 0.0),
            false => (
                Self::Fade {
                    from,
                    target,
                    started_at: now,
                    duration,
                },
                from,
            ),
        }
    }

    fn advance(self, now: Instant, ease: impl Fn(f32) -> f32) -> (Self, f32) {
        match self {
            Self::Hidden => (Self::Hidden, 0.0),
            Self::Shown => (Self::Shown, 1.0),
            Self::Fade {
                from,
                target,
                started_at,
                duration,
            } => {
                let raw = now.saturating_duration_since(started_at).as_secs_f32()
                    / duration.as_secs_f32();
                match raw >= 1.0 {
                    true if target >= 1.0 => (Self::Shown, 1.0),
                    true => (Self::Hidden, 0.0),
                    false => (self, from + (target - from) * ease(raw).clamp(0.0, 1.0)),
                }
            }
        }
    }

    fn wants_open(self) -> bool {
        match self {
            Self::Hidden => false,
            Self::Shown => true,
            Self::Fade { target, .. } => target >= 1.0,
        }
    }

    fn is_fading(self) -> bool {
        matches!(self, Self::Fade { .. })
    }

    fn transition(
        self,
        alpha: f32,
        open: bool,
        animate_close: bool,
        now: Instant,
        duration: Duration,
    ) -> (Self, f32) {
        match (self.wants_open(), open, animate_close) {
            (same, want, _) if same == want => (self, alpha),
            (_, true, _) if alpha == 0.0 => (Self::Shown, 1.0),
            (_, true, _) => Self::fade(alpha, 1.0, now, duration.mul_f32(1.0 - alpha)),
            (_, false, false) => (Self::Hidden, 0.0),
            (_, false, true) => Self::fade(alpha, 0.0, now, duration.mul_f32(alpha)),
        }
    }
}

#[derive(Default)]
struct ModalScrim {
    phase: ScrimPhase,
    deferred: bool,
}

impl ModalScrim {
    fn sample(
        &mut self,
        has_dialog: bool,
        has_sheet: bool,
        window: &mut Window,
        cx: &App,
    ) -> Option<(f32, bool)> {
        let open = has_dialog || has_sheet;
        let now = cx.background_executor().now();
        let motion = cx.theme().motion_tokens();
        let duration = if cx.reduce_motion() {
            Duration::ZERO
        } else {
            motion.duration_normal
        };
        let (phase, alpha) = self.phase.advance(now, |t| motion.easing_enter.sample(t));
        let (phase, alpha) = phase.transition(alpha, open, self.deferred, now, duration);
        self.phase = phase;
        self.deferred = if open { has_dialog } else { self.deferred };
        phase.is_fading().then(|| window.request_animation_frame());
        (open || alpha > 0.0).then_some((alpha, self.deferred))
    }
}

impl Desktop {
    fn render_modal_scrim(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (has_dialog, has_sheet) = (window.has_active_dialog(cx), window.has_active_sheet(cx));
        let open = has_dialog || has_sheet;
        let (alpha, is_deferred) = self.scrim.sample(has_dialog, has_sheet, window, cx)?;
        let radii = gpui_component::window_corner_radii(window, cx);
        let scrim = div()
            .id("modal-scrim")
            .absolute()
            .inset_0()
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .bg(theme::dialog_scrim(cx).opacity(alpha))
            .when(open, |el| {
                el.occlude()
                    .when(has_dialog, |el| {
                        el.window_control_area(WindowControlArea::Drag)
                    })
                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            });
        Some(match is_deferred {
            true => deferred(scrim)
                .with_priority(DIALOG_SCRIM_LAYER)
                .into_any_element(),
            false => scrim.into_any_element(),
        })
    }
}
