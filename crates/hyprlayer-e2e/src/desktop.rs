//! The GPUI desktop in a `TestAppContext`, inside `gpui_component::Root` as the app runs it,
//! attached to a sandbox's server. Keys and clicks go the way the drive bridge sends them.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Context, Entity, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta,
    ScrollEvent, TestAppContext, VisualTestContext, Window, WindowHandle,
};
use gpui_component::Root;
use hyprlayer_client::hosts::Target;
use hyprlayer_client::paths::AppPaths;
use hyprlayer_client::ssh::SshSetup;
use hyprlayer_core::models::ReleaseNotes;
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::desktop::Desktop;
use hyprlayer_desktop::drive;
use hyprlayer_desktop::features::library::DOC;
use hyprlayer_desktop::features::tour::release_notes::Release;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_desktop::navigation::Navigation;
use hyprlayer_desktop::notify::Target as NoticeTarget;
use hyprlayer_desktop::shell;
use hyprlayer_desktop::tabs::tree::{SESSION, TabSpec};
use hyprlayer_ui::track::{Aim, Tracker};
use serde_json::Value;

use crate::Sandbox;
use crate::proxy::Proxy;

/// The desktop's tour store, in its config dir.
pub const TOUR_FILE: &str = "native-tour.json";
pub const RELEASE_NOTES_FILE: &str = "native-release-notes.json";

/// A release and its notes, which `Shell::open_fresh_on` runs in place of this build's, so a
/// scenario never needs a changelog entry for this crate's version.
pub fn release(version: &str, summary: &str, notes: &[&str]) -> Release {
    Release {
        version: version.into(),
        notes: Some(ReleaseNotes {
            version: version.into(),
            date: "2026-12-03".into(),
            summary: summary.into(),
            notes: notes.iter().map(|n| n.to_string()).collect(),
            ..ReleaseNotes::default()
        }),
    }
}

pub fn release_split(
    version: &str,
    summary: &str,
    improvements: &[&str],
    fixes: &[&str],
) -> Release {
    let owned = |notes: &[&str]| notes.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let mut split = release(version, summary, &[improvements, fixes].concat());
    if let Some(notes) = split.notes.as_mut() {
        notes.improvements = owned(improvements);
        notes.fixes = owned(fixes);
    }
    split
}

/// An ssh for the desktop that reaches nothing and asks nothing of the user's `~/.ssh`;
/// `program` is the test's `CARGO_BIN_EXE_fake-ssh`.
pub fn unreachable_ssh(sandbox: &Sandbox, program: &str) -> SshSetup {
    SshSetup {
        program: PathBuf::from(program),
        askpass: None,
        socket_dir: sandbox.given.join("askpass"),
        control_dir: None,
        prompt_timeout: Duration::from_secs(95),
    }
}

// WHY: one copy per desktop, since rewriting a binary a live relay still runs breaks its signature on macOS.
pub fn relayed_ssh(sandbox: &Sandbox, program: &str, name: &str, config: &str) -> SshSetup {
    let dir = sandbox.root.join("relay-ssh").join(name);
    std::fs::create_dir_all(&dir).expect("make the relay dir");
    let source = Path::new(program);
    let program = dir.join(source.file_name().expect("a binary name"));
    std::fs::copy(source, &program).expect("copy relay_ssh");
    let socket = sandbox.socket().display().to_string();
    std::fs::write(dir.join("relay-socket"), socket).expect("write the relay's socket");
    std::fs::write(dir.join("ssh_config"), config).expect("write the ssh config");
    SshSetup {
        program,
        askpass: None,
        socket_dir: dir,
        control_dir: None,
        prompt_timeout: Duration::from_secs(95),
    }
}

pub struct Shell {
    pub cx: TestAppContext,
    pub window: WindowHandle<Root>,
    pub desktop: Entity<Desktop>,
    pub config_dir: PathBuf,
    gate: bool,
    /// The version and notes a reopen runs again.
    release: Release,
    /// The desktop's link to the sandbox's server; `None` when `open_as` pointed it elsewhere.
    proxy: Option<Proxy>,
}

pub fn draw_requested_frames(cx: &mut TestAppContext) -> usize {
    let windows = cx.update(|cx| cx.windows());
    let ran = windows
        .into_iter()
        .filter_map(|window| {
            cx.update_window(window, |_, window, cx| window.simulate_next_frame(cx))
                .ok()
        })
        .sum();
    cx.run_until_parked();
    ran
}

pub fn mac() -> bool {
    cfg!(target_os = "macos")
}

/// The open tab of `kind` holding `key`.
fn tab_holding(dump: &Value, kind: &str, key: &str) -> Option<u32> {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|pane| pane["tabs"].as_array().into_iter().flatten())
    .find(|tab| tab["kind"] == kind && tab["key"].as_str() == Some(key))
    .and_then(|tab| u32::try_from(tab["id"].as_u64()?).ok())
}

/// The title of a tab `Shell::show_plan` adopts to reach a plan.
pub const PLAN_SESSION_TITLE: &str = "Plan session";

const BETWEEN_KEYS: Duration = Duration::from_millis(50);

/// Every tour seen through a version far ahead, so no scenario but the tour's own meets it.
const SETTLED_TOUR: &str = r#"{"lastSeenVersion":"999.0.0","seen":["critters.rings"],"firstRun":{"status":"done","stepIds":[],"index":0},"mergeQueue":{"status":"done","stepIds":[],"index":0},"projectPath":null}"#;

/// Notes seen through the same far-ahead version: a settled tour store reads as an upgrade.
const SETTLED_RELEASE_NOTES: &str = r#"{"seenVersion":"999.0.0"}"#;

/// A profile for a scenario about something else: its tour and release notes settled and setup's
/// gate off.
pub fn settle(config: Config) -> Config {
    std::fs::write(config.paths.config.join(TOUR_FILE), SETTLED_TOUR).expect("settle the tour");
    std::fs::write(
        config.paths.config.join(RELEASE_NOTES_FILE),
        SETTLED_RELEASE_NOTES,
    )
    .expect("settle the release notes");
    Config {
        setup_gate: false,
        ..config
    }
}

impl Shell {
    /// A profile whose tour is settled, with setup's gate off.
    pub fn open(io: &Io, sandbox: &Sandbox) -> Self {
        Self::open_with(io, sandbox, "proxy", None)
    }

    pub fn open_again(io: &Io, sandbox: &Sandbox, proxy: Option<Proxy>) -> Self {
        Self::launch(
            io,
            sandbox,
            sandbox.root.join("proxy"),
            proxy,
            false,
            true,
            |c| c,
        )
    }

    /// Another launch on the same desktop dirs takes a fresh `proxy` name; `omarchy` is the
    /// Omarchy state dir it follows.
    pub fn open_with(
        io: &Io,
        sandbox: &Sandbox,
        proxy_name: &str,
        omarchy: Option<PathBuf>,
    ) -> Self {
        let proxy_dir = sandbox.root.join(proxy_name);
        let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
        Self::launch(io, sandbox, proxy_dir, Some(proxy), false, true, |c| {
            Config { omarchy, ..c }
        })
    }

    /// A first launch: no tour file, and setup opens on a missing CLI config.
    pub fn open_fresh(io: &Io, sandbox: &Sandbox) -> Self {
        Self::open_fresh_on(io, sandbox, Release::bundled())
    }

    /// `open_fresh`, running `release` in place of this build's version and notes.
    pub fn open_fresh_on(io: &Io, sandbox: &Sandbox, release: Release) -> Self {
        let proxy_dir = sandbox.root.join("proxy");
        let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
        Self::launch(io, sandbox, proxy_dir, Some(proxy), true, false, |c| {
            Config { release, ..c }
        })
    }

    /// `reopen` on `release`, as the first launch after an update.
    pub fn update_to(self, io: &Io, sandbox: &Sandbox, release: Release) -> Self {
        Self { release, ..self }.reopen(io, sandbox)
    }

    /// Quits and starts the desktop again on the same profile, as a relaunch does.
    pub fn reopen(self, io: &Io, sandbox: &Sandbox) -> Self {
        self.reopen_after(io, sandbox, |_| {})
    }

    /// `reopen`, with `between` run on the config dir while no client is up.
    pub fn reopen_after(self, io: &Io, sandbox: &Sandbox, between: impl FnOnce(&Path)) -> Self {
        let Self {
            cx,
            proxy,
            gate,
            config_dir,
            release,
            ..
        } = self;
        cx.update(|cx| cx.quit());
        between(&config_dir);
        Self::launch(
            io,
            sandbox,
            sandbox.root.join("proxy"),
            proxy,
            gate,
            false,
            |c| Config { release, ..c },
        )
    }

    /// `reopen`, but the quit runs the app's quit handlers as the platform's terminate does;
    /// the test platform's own `quit` skips them.
    pub fn relaunch(self, io: &Io, sandbox: &Sandbox) -> Self {
        let Self {
            cx,
            proxy,
            gate,
            release,
            ..
        } = self;
        cx.quit();
        let proxy_dir = sandbox.root.join("proxy");
        Self::launch(io, sandbox, proxy_dir, proxy, gate, false, |c| Config {
            release,
            ..c
        })
    }

    /// `tour` writes the settled tour file first; `setup` adjusts the config before that.
    fn launch(
        io: &Io,
        sandbox: &Sandbox,
        proxy_dir: PathBuf,
        proxy: Option<Proxy>,
        gate: bool,
        tour: bool,
        setup: impl FnOnce(Config) -> Config,
    ) -> Self {
        let dir = sandbox.root.join("desktop");
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        let config = setup(
            Config::new(
                "ai.brightblock.hyprlayer.e2e".into(),
                paths,
                Some(Target::LocalProfile(proxy_dir)),
            )
            .expect("prepare the desktop's profile"),
        );
        let config = Config {
            setup_gate: gate,
            ..if tour { settle(config) } else { config }
        };
        Self::start(io, config, proxy)
    }

    /// A desktop on the profile `<root>/<name>`, attached to the sandbox's server unless `setup`
    /// points it elsewhere.
    pub fn open_as(
        io: &Io,
        sandbox: &Sandbox,
        name: &str,
        setup: impl FnOnce(Config) -> Config,
    ) -> Self {
        let config = settle(setup(Self::config_as(sandbox, name)));
        let proxy_dir = sandbox.root.join(format!("proxy-{name}"));
        let proxy = (config.target == Target::LocalProfile(proxy_dir.clone()))
            .then(|| Proxy::start(io.handle(), &proxy_dir, sandbox.socket()));
        Self::start(io, config, proxy)
    }

    /// Quits and relaunches `open_as`'s desktop on the same profile, through the proxy it bound.
    pub fn reopen_as(
        self,
        io: &Io,
        sandbox: &Sandbox,
        name: &str,
        setup: impl FnOnce(Config) -> Config,
    ) -> Self {
        let Self { cx, proxy, .. } = self;
        cx.update(|cx| cx.quit());
        Self::start(io, settle(setup(Self::config_as(sandbox, name))), proxy)
    }

    fn config_as(sandbox: &Sandbox, name: &str) -> Config {
        let dir = sandbox.root.join(name);
        let paths = AppPaths {
            config: dir.join("config"),
            data: dir.join("data"),
            log: dir.join("logs"),
        };
        Config::new(
            "ai.brightblock.hyprlayer.e2e".into(),
            paths,
            Some(Target::LocalProfile(
                sandbox.root.join(format!("proxy-{name}")),
            )),
        )
        .expect("prepare the desktop's profile")
    }

    fn start(io: &Io, config: Config, proxy: Option<Proxy>) -> Self {
        let (config_dir, gate) = (config.paths.config.clone(), config.setup_gate);
        let release = config.release.clone();
        let mut cx = TestAppContext::single();
        cx.executor().allow_parking();
        cx.update(shell::init);
        let mut desktop = None;
        let io = io.clone();
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| Desktop::new(config, io, window, cx));
            desktop = Some(view.clone());
            Root::new(view, window, cx)
        });
        let desktop = desktop.expect("the window builds its root view");
        Self {
            cx,
            window,
            desktop,
            config_dir,
            gate,
            release,
            proxy,
        }
    }

    /// The link a scenario stalls or cuts.
    pub fn link(&self) -> &Proxy {
        self.proxy
            .as_ref()
            .expect("a shell on the sandbox's server has a proxy")
    }

    pub fn tour_file(&self) -> PathBuf {
        self.config_dir.join(TOUR_FILE)
    }

    pub fn release_notes_file(&self) -> PathBuf {
        self.config_dir.join(RELEASE_NOTES_FILE)
    }

    pub fn dump(&mut self) -> Value {
        self.cx.run_until_parked();
        let desktop = self.desktop.clone();
        self.cx.read(|cx| desktop.read(cx).dump(cx))
    }

    /// Runs the foreground until `done` holds or `within` passes; the io thread wakes GPUI tasks
    /// from outside the test thread, so this polls rather than parks.
    pub fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> (bool, Value) {
        let deadline = Instant::now() + within;
        loop {
            draw_requested_frames(&mut self.cx);
            let dump = self.dump();
            if done(&dump) {
                return (true, dump);
            }
            if Instant::now() >= deadline {
                return (false, dump);
            }
            std::thread::sleep(Duration::from_millis(50));
            // GPUI timers (debounces, the offline ticker) run on the test's clock, not the wall's.
            self.cx.executor().advance_clock(Duration::from_millis(50));
        }
    }

    /// Opens `workstream` from the sidebar, then `session`'s tab from the status bar's sessions list.
    pub fn open_session(&mut self, workstream: &str, session: &str, within: Duration) -> bool {
        let (row, item) = (
            format!("workstreams:{workstream}"),
            format!("sessions:{session}"),
        );
        self.wait(within, |d| painted(d, &row)).0
            && self.click(&row)
            && self.wait(within, |d| painted(d, "status-sessions")).0
            && self.click("status-sessions")
            && self.wait(within, |d| painted(d, &item)).0
            && self.click(&item)
    }

    /// A keystroke in GPUI's syntax; whether a binding handled it.
    pub fn key(&mut self, keystroke: &str) -> bool {
        let key = parse(keystroke);
        let handled = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                window.dispatch_keystroke(key, cx)
            })
            .unwrap_or(false);
        self.cx.run_until_parked();
        handled
    }

    /// `key` as the OS repeats it while the key stays down.
    pub fn key_held(&mut self, keystroke: &str) {
        let keystroke = parse(keystroke).with_simulated_ime();
        let held = PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: true,
            prefer_character_input: false,
        });
        let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
            window.dispatch_event(held, cx)
        });
        self.cx.run_until_parked();
    }

    /// A `commands.ts` command's default chord on this platform.
    pub fn chord(&mut self, id: &str) -> (String, bool) {
        let keystroke = default_chord(id);
        let handled = self.key(&keystroke);
        self.release(&keystroke);
        (keystroke, handled)
    }

    /// A taller window paints a long page whole, so every row is clickable without scrolling.
    pub fn resize(&mut self, width: f32, height: f32) {
        let vcx = VisualTestContext::from_window(self.window.into(), &self.cx);
        vcx.simulate_resize(gpui::size(gpui::px(width), gpui::px(height)));
        self.cx.run_until_parked();
    }

    pub fn bounds_of(&mut self, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
        self.cx.run_until_parked();
        self.cx.read(|cx| Tracker::find(cx, id))
    }

    pub fn click(&mut self, id: &str) -> bool {
        self.press_id(id, MouseButton::Left)
    }

    fn press_id(&mut self, id: &str, button: MouseButton) -> bool {
        self.cx.run_until_parked();
        let aim = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, button, cx)
            })
            .ok()
            .flatten();
        self.cx.run_until_parked();
        landed(id, aim)
    }

    /// A left click at `at`, in window coordinates.
    pub fn click_at(&mut self, at: Point<Pixels>) {
        self.cx.run_until_parked();
        let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
            drive::click(window, at, cx)
        });
        self.cx.run_until_parked();
    }

    /// `key` with its release, as a focused element's Enter or Space click needs.
    pub fn press_key(&mut self, keystroke: &str) {
        let keystroke = parse(keystroke).with_simulated_ime();
        self.input([PlatformInput::KeyDown(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        })]);
        self.lift(keystroke);
    }

    pub fn release(&mut self, keystroke: &str) {
        self.lift(parse(keystroke));
    }

    fn lift(&mut self, keystroke: Keystroke) {
        self.input([PlatformInput::KeyUp(KeyUpEvent { keystroke })]);
        self.advance_clock(BETWEEN_KEYS);
    }

    /// Opens `id`'s context menu as a right-click does; the menu paints on the next frame.
    pub fn right_click(&mut self, id: &str) -> bool {
        self.press_id(id, MouseButton::Right)
    }

    /// Moves the pointer onto `id`'s centre, as a hover does.
    pub fn hover(&mut self, id: &str) -> bool {
        self.cx.run_until_parked();
        let Some(bounds) = self.cx.read(|cx| Tracker::find(cx, id)) else {
            return false;
        };
        let moved = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                drive::hover(window, bounds.center(), cx)
            })
            .is_ok();
        self.cx.run_until_parked();
        moved
    }

    pub fn hover_tips(&mut self, id: &str) -> Vec<String> {
        self.move_to(gpui::point(gpui::px(600.0), gpui::px(300.0)));
        self.advance_clock(Duration::from_millis(400));
        let Some(at) = self.bounds_of(id).map(|b| b.center()) else {
            return Vec::new();
        };
        self.move_to(at);
        self.advance_clock(Duration::from_millis(700));
        self.dump()["painted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p.as_str()?.strip_prefix("tooltip:").map(str::to_string))
            .collect()
    }

    /// Advances GPUI's test clock and settles any timers or animations that wake.
    pub fn advance_clock(&mut self, duration: Duration) {
        self.cx.executor().advance_clock(duration);
        self.cx.run_until_parked();
    }

    /// Delivers `n` frames, as the display would, and counts the view redraws they asked for:
    /// an element animated with `with_animation` asks for one every frame.
    pub fn next_frames(&mut self, n: usize) -> usize {
        (0..n)
            .map(|_| {
                self.cx.run_until_parked();
                draw_requested_frames(&mut self.cx)
            })
            .sum()
    }

    /// An unstarted agent tab carrying `docs` as `(path, role)`, the way `openPlanStageTab` seeds
    /// a stage tab with the plan it was started for. Answers the tab's id; a plan's chip is
    /// `plan-chip:<path>`, any other doc's `doc-chip:<path>`.
    pub fn seed_doc_tab(&mut self, workstream: &str, docs: &[(&str, &str)]) -> u32 {
        let spec = docs
            .iter()
            .fold(TabSpec::agent("Agent"), |spec, (path, role)| {
                spec.with_doc(path, role)
            });
        let ws = workstream.to_string();
        self.nav(move |n, _, cx| n.open_tab(&ws, spec, cx))
            .unwrap_or_default()
    }

    /// Shows the doc tab over `path`, opening one in `workstream` if none holds it.
    pub fn open_doc_tab(&mut self, workstream: &str, path: &str) {
        match tab_holding(&self.dump(), DOC, path) {
            Some(id) => {
                self.show_tab(id);
            }
            None => {
                let (ws, spec) = (workstream.to_string(), TabSpec::keyed(DOC, path, "Doc"));
                self.nav(move |n, _, cx| n.open_tab(&ws, spec, cx));
            }
        }
    }

    /// Shows `session`'s tab, adopting it into `workstream` if no tab holds it, then the aside's
    /// Plan panel over the plan that session names.
    pub fn show_plan(&mut self, workstream: &str, session: &str) -> bool {
        let open = tab_holding(&self.dump(), SESSION, session);
        let shown = match open {
            Some(id) => self.show_tab(id),
            None => {
                let (ws, spec) = (
                    workstream.to_string(),
                    TabSpec {
                        adopted: true,
                        ..TabSpec::keyed(SESSION, session, PLAN_SESSION_TITLE)
                    },
                );
                self.nav(move |n, _, cx| n.open_tab(&ws, spec, cx))
                    .is_some()
            }
        };
        let segment = "aside-view:plan";
        let (offered, _) = self.wait(Duration::from_secs(30), |d| painted(d, segment));
        shown && offered && self.click(segment)
    }

    /// Shows the tab `id` holds in the first pane, by its pill.
    pub fn show_tab(&mut self, id: u32) -> bool {
        self.click(&format!("tab:1:{id}"))
    }

    /// Answers the "Open" dialog now waiting with `paths`, for the composer's Add files.
    pub fn pick_paths(&mut self, paths: Vec<PathBuf>) {
        self.cx.simulate_path_prompt_response(move |_| Some(paths));
        self.cx.run_until_parked();
    }

    /// The test platform's clipboard text.
    pub fn clipboard_text(&mut self) -> Option<String> {
        self.cx.read_from_clipboard().and_then(|c| c.text())
    }

    /// Selects everything in the focused field and deletes it.
    pub fn clear_field(&mut self) {
        self.key(if mac() { "cmd-a" } else { "ctrl-a" });
        self.key("backspace");
    }

    /// Clicks a field, empties it and types `text`.
    pub fn fill(&mut self, id: &str, text: &str) -> bool {
        let clicked = self.click(id);
        self.clear_field();
        if !text.is_empty() {
            self.type_text(text);
        }
        clicked
    }

    /// Clicks `first`, then `field`, and types `text` there before any task runs, so the input
    /// lands ahead of whatever `first` started (a read in flight, say).
    pub fn click_then_type(&mut self, first: &str, field: &str, text: &str) -> bool {
        self.cx.run_until_parked();
        let found = self
            .cx
            .read(|cx| Tracker::find(cx, first).zip(Tracker::find(cx, field)));
        let Some((first, field)) = found else {
            return false;
        };
        let typed = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                drive::click(window, first.center(), cx);
                drive::click(window, field.center(), cx);
                // The focused input registers its handler when it paints.
                window.draw(cx).clear(cx);
                text.chars()
                    .map(|c| parse(&c.to_string()).with_simulated_ime())
                    .all(|k| window.dispatch_keystroke(k, cx))
            })
            .unwrap_or(false);
        self.cx.run_until_parked();
        typed
    }

    /// Typed into whatever has focus, as an IME commit would arrive.
    pub fn type_text(&mut self, text: &str) {
        let mut vcx = VisualTestContext::from_window(self.window.into(), &self.cx);
        vcx.simulate_input(text);
        self.cx.run_until_parked();
    }

    /// Closes every tab but the first of `kind`, each by selecting it and pressing `tab.close`;
    /// whether every press was handled.
    pub fn close_tabs_but(&mut self, kind: &str) -> bool {
        let others = tabs_but(&self.dump(), kind);
        others
            .iter()
            .all(|tab| self.click(tab) && self.chord("tab.close").1)
    }

    pub fn nav<R>(
        &mut self,
        f: impl FnOnce(&mut Navigation, &mut Window, &mut Context<Navigation>) -> R,
    ) -> R {
        let nav = self.cx.read(|cx| self.desktop.read(cx).navigation.clone());
        let out = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                nav.update(cx, |n, cx| f(n, window, cx))
            })
            .expect("the window is open");
        self.cx.run_until_parked();
        out
    }

    pub fn bounds(&mut self) -> gpui::Bounds<gpui::Pixels> {
        self.cx
            .update_window(self.window.into(), |_, window, _| window.bounds())
            .expect("the window is open")
    }

    /// One drive bridge op, answered as the bridge answers it.
    pub fn ask(&mut self, request: Value) -> Value {
        let (window, desktop) = (self.window.into(), self.desktop.clone());
        self.cx
            .update(|cx| drive::ask(&request, window, &desktop, cx))
    }

    /// A chord and a bridge op in one update, since test mode draws dirty windows only when the
    /// outermost update returns; the dump just before the op, and its answer.
    pub fn ask_after_chord(&mut self, id: &str, request: Value) -> (Value, Value) {
        let key = parse(&default_chord(id));
        let (window, desktop): (gpui::AnyWindowHandle, _) =
            (self.window.into(), self.desktop.clone());
        let read = self.cx.update(|cx| {
            window
                .update(cx, |_, window, cx| window.dispatch_keystroke(key, cx))
                .expect("the window is open");
            let before = desktop.read(cx).dump(cx);
            (before, drive::ask(&request, window, &desktop, cx))
        });
        self.cx.run_until_parked();
        read
    }

    /// The window's close button, as the platform asks the app; whether the window closed.
    pub fn close_window(&mut self) -> bool {
        let mut vcx = VisualTestContext::from_window(self.window.into(), &self.cx);
        let closed = vcx.simulate_close();
        self.cx.run_until_parked();
        closed
    }

    /// An action by its registered name, as a menu item sends it; whether that name exists.
    pub fn action(&mut self, name: &str) -> bool {
        let Ok(action) = self.cx.update(|cx| cx.build_action(name, None)) else {
            return false;
        };
        let sent = self
            .cx
            .update_window(self.window.into(), |_, window, cx| {
                window.dispatch_action(action, cx)
            })
            .is_ok();
        self.cx.run_until_parked();
        sent
    }

    pub fn set_visible(&mut self, visible: bool) {
        let visibility = if visible {
            gpui::WindowVisibility::Visible
        } else {
            gpui::WindowVisibility::Hidden
        };
        self.cx
            .simulate_window_visibility_change(self.window.into(), visibility);
    }

    pub fn quit(self) -> Option<Proxy> {
        self.cx.update(|cx| cx.quit());
        self.proxy
    }

    fn input(&mut self, events: impl IntoIterator<Item = PlatformInput>) {
        self.cx.run_until_parked();
        let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
            for event in events {
                window.dispatch_event(event, cx);
            }
        });
        self.cx.run_until_parked();
    }

    /// The pointer moves to `at`, in window coordinates, with no button down.
    pub fn move_to(&mut self, at: Point<Pixels>) {
        self.input([PlatformInput::MouseMove(MouseMoveEvent {
            position: at,
            pressed_button: None,
            modifiers: Modifiers::default(),
        })]);
    }

    pub fn drag_through(
        &mut self,
        from: Point<Pixels>,
        path: &[Point<Pixels>],
        mut each: impl FnMut(&mut Self),
    ) {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        self.move_to(from);
        self.input([PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: from,
            modifiers,
            click_count: 1,
            first_mouse: false,
        })]);
        each(self);
        for at in path {
            self.input([PlatformInput::MouseMove(MouseMoveEvent {
                position: *at,
                pressed_button: Some(button),
                modifiers,
            })]);
            each(self);
        }
        self.input([PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: path.last().copied().unwrap_or(from),
            modifiers,
            click_count: 1,
        })]);
        each(self);
    }

    /// A left-button press at `from`, a move to `to` and the release there.
    pub fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        self.input([
            PlatformInput::MouseMove(MouseMoveEvent {
                position: from,
                pressed_button: None,
                modifiers,
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: from,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: to,
                pressed_button: Some(button),
                modifiers,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position: to,
                modifiers,
                click_count: 1,
            }),
        ]);
    }

    pub fn copy_across(&mut self, from: Point<Pixels>, to: Point<Pixels>) -> String {
        self.cx
            .write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
        self.drag(from, to);
        self.key(if mac() { "cmd-c" } else { "ctrl-c" });
        self.clipboard_text().unwrap_or_default()
    }

    pub fn double_click(&mut self, at: Point<Pixels>) {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        self.input((1..=2).flat_map(|click_count| {
            [
                PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position: at,
                    modifiers,
                    click_count,
                    first_mouse: false,
                }),
                PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position: at,
                    modifiers,
                    click_count,
                }),
            ]
        }));
    }

    /// A mouse wheel's `lines` at `at`; positive rolls away from the user.
    pub fn scroll(&mut self, at: Point<Pixels>, lines: f32) {
        self.input([PlatformInput::Scroll(ScrollEvent {
            position: at,
            delta: ScrollDelta::Lines(gpui::point(0.0, lines)),
            ..Default::default()
        })]);
    }

    /// The window gains or loses the user's focus, as switching apps does.
    pub fn set_active(&mut self, active: bool) {
        if active {
            let _ = self
                .cx
                .update_window(self.window.into(), |_, window, _| window.activate_window());
        } else {
            VisualTestContext::from_window(self.window.into(), &self.cx).deactivate_window();
        }
        self.cx.run_until_parked();
    }

    pub fn is_active(&mut self) -> bool {
        self.cx
            .update_window(self.window.into(), |_, window, _| window.is_window_active())
            .unwrap_or(false)
    }

    pub fn click_notification(&mut self, title: &str) -> Value {
        let dump = self.dump();
        let target = (dump["effects"].as_array().into_iter().flatten().rev())
            .find(|e| {
                e["op"] == "notify" && e["title"].as_str().is_some_and(|t| t.ends_with(title))
            })
            .map(|e| e["target"].clone())
            .unwrap_or_default();
        let clicked = serde_json::from_value::<NoticeTarget>(target.clone()).ok();
        if let Some(target) = clicked.and_then(|t| NoticeTarget::from_id(&t.to_id(1))) {
            hyprlayer_desktop::notify::click(target);
        }
        target
    }

    pub fn click_dismisses(&mut self, title: &str) -> bool {
        self.nav(|n, _, cx| n.go(hyprlayer_desktop::navigation::Route::Home, cx));
        self.set_active(false);
        // WHY: while a list is being read again the app can't tell, and a click opens.
        self.wait(Duration::from_secs(1), |_| false);
        let from = self.dump()["shell"]["route"].clone();
        self.click_notification(title);
        self.wait(Duration::from_millis(1500), |_| false);
        !self.is_active() && self.dump()["shell"]["route"] == from
    }

    pub fn on_screen(&mut self, id: &str, within: &str) -> bool {
        let edges = self.bounds_of(id).zip(self.bounds_of(within));
        edges.is_some_and(|(b, w)| {
            b.top() >= w.top() && b.bottom() <= w.bottom() && b.size.height > gpui::px(0.)
        })
    }
}

pub fn landed(id: &str, aim: Option<Aim>) -> bool {
    match aim {
        Some(Aim::Open(_)) => true,
        Some(Aim::Covered { by, .. }) => {
            eprintln!("[e2e] press missed: {}", drive::covered(id, &by));
            false
        }
        None => false,
    }
}

pub fn painted(dump: &Value, id: &str) -> bool {
    dump["painted"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|p| p.as_str() == Some(id)))
}

pub fn sidebar_line(dump: &Value, workstream: &str) -> Option<String> {
    let prefix = format!("sidebar-line:{workstream}:");
    (dump["painted"].as_array()?.iter())
        .find_map(|id| id.as_str()?.strip_prefix(&prefix).map(str::to_string))
}

pub fn shell(dump: &Value) -> &Value {
    &dump["shell"]
}

/// The recorder's notifications as (title, body), oldest first.
pub fn notified(dump: &Value) -> Vec<(String, String)> {
    let field = |e: &Value, key: &str| e[key].as_str().unwrap_or_default().to_string();
    dump["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["op"] == "notify")
        .map(|e| (field(e, "title"), field(e, "body")))
        .collect()
}

/// The notifications recorded after the first `from`.
pub fn notified_since(dump: &Value, from: usize) -> Vec<(String, String)> {
    notified(dump).into_iter().skip(from).collect()
}

pub fn page(dump: &Value) -> &str {
    dump["shell"]["route"]["page"].as_str().unwrap_or_default()
}

/// The shown workstream's tabs as (pane, [titles], active tab id).
pub fn panes(dump: &Value) -> Vec<(u64, Vec<String>, Option<u64>)> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let titles = p["tabs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["title"].as_str().map(str::to_string))
                .collect();
            (
                p["id"].as_u64().unwrap_or_default(),
                titles,
                p["active"].as_u64(),
            )
        })
        .collect()
}

/// The shown workstream's `tab:<pane>:<id>` controls, but the first tab of `kind`.
fn tabs_but(dump: &Value, kind: &str) -> Vec<String> {
    let mut kept = false;
    let mut others = Vec::new();
    for pane in dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        for tab in pane["tabs"].as_array().into_iter().flatten() {
            if !kept && tab["kind"] == kind {
                kept = true;
            } else {
                others.push(format!("tab:{}:{}", pane["id"], tab["id"]));
            }
        }
    }
    others
}

pub fn active_title(dump: &Value) -> Option<String> {
    let focused = dump["shell"]["tabs"]["focused"].as_u64()?;
    let pane = dump["shell"]["tabs"]["panes"]
        .as_array()?
        .iter()
        .find(|p| p["id"].as_u64() == Some(focused))?;
    let active = pane["active"].as_u64()?;
    pane["tabs"]
        .as_array()?
        .iter()
        .find(|t| t["id"].as_u64() == Some(active))?["title"]
        .as_str()
        .map(str::to_string)
}

fn parse(keystroke: &str) -> Keystroke {
    let os = if mac() {
        gpui::OperatingSystem::Mac
    } else {
        gpui::OperatingSystem::Linux
    };
    Keystroke::parse_with_os(keystroke, os).expect("a keystroke")
}

/// A `commands.ts` command's default chord on this platform, as a GPUI keystroke.
fn default_chord(id: &str) -> String {
    let cmd = keymap::command(id).expect("a command id");
    let chord = keymap::chords(cmd, mac())
        .first()
        .copied()
        .expect("a default chord");
    keymap::keystroke(chord, mac())
}
