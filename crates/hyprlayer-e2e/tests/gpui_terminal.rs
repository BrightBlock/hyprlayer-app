//! The GPUI terminal view against the real server: claude's `/effort` capture in the screen stub,
//! attached from the desktop in a `TestAppContext`. After every step the grid's painted text must
//! equal the `FrameScreen` it paints. Then the scripts dock (`ScriptDock.tsx`). Needs
//! `--features gpui`.
#![cfg(unix)] // windows: PowerShell rejects its stub's POSIX-quoted command line (`Unexpected token`), its shell steps type POSIX sh (`cat -v`, Ctrl+D), it checks its shells exited with `ps`, and its key, paste and drop probes are typed as `sh '<script>'` into a tab whose PATH lacks Git's `usr/bin`, where sh, stty, dd and od live (a Dec 22 Windows probe running Git's sh.exe there: `stty: command not found`)

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::Focusable as _;
use gpui::{
    AnyWindowHandle, AppContext as _, ClipboardItem, Entity, EntityInputHandler as _, Keystroke,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    ScrollDelta, ScrollEvent, TestAppContext, point, px, size,
};
use gpui_component::Root;
use hyprlayer_client::hosts::Target;
use hyprlayer_client::paths::AppPaths;
use hyprlayer_core::ScriptKind;
use hyprlayer_core::models::TerminalEvent;
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::settings::DEFAULT_ENGINE_ID;
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::desktop::Desktop;
use hyprlayer_desktop::features::terminal::{self, Kind};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::tabs::tree::TabSpec;
use hyprlayer_desktop::{keymap, shell};
use hyprlayer_e2e::agent_stub::{SCREEN_TUI, install, set_engine};
use hyprlayer_e2e::desktop::{draw_requested_frames, settle};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json, keystrokes, text};
use hyprlayer_server::client::RawTerminalEvent;
use hyprlayer_ui::track::Tracker;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const SETTLE: Duration = Duration::from_secs(30);
const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/fixtures/claude_tui/effort-2.1.330-120x40.bin"
);

/// Forwards each desktop connection to the server; `cut` drops every live one, and `hold` keeps
/// the server's replies back until released.
struct Proxy {
    cut: tokio::sync::watch::Sender<u64>,
    hold: tokio::sync::watch::Sender<bool>,
    fail_attach: Arc<AtomicBool>,
}

impl Proxy {
    fn start(io: &Io, listen: &std::path::Path, upstream: std::path::PathBuf) -> Self {
        std::fs::create_dir_all(listen.parent().expect("socket dir")).expect("the proxy dir");
        let listener = io
            .handle()
            .block_on(async { tokio::net::UnixListener::bind(listen) })
            .expect("bind the proxy socket");
        let (cut, cuts) = tokio::sync::watch::channel(0);
        let (hold, holds) = tokio::sync::watch::channel(false);
        let fail_attach = Arc::new(AtomicBool::new(false));
        let (holder, fails) = (hold.clone(), fail_attach.clone());
        io.handle().spawn(async move {
            while let Ok((down, _)) = listener.accept().await {
                let Ok(up) = tokio::net::UnixStream::connect(&upstream).await else {
                    continue;
                };
                let (mut cuts, mut holds) = (cuts.clone(), holds.clone());
                let (holder, fails) = (holder.clone(), fails.clone());
                cuts.mark_unchanged();
                tokio::spawn(async move {
                    let ((mut down_r, mut down_w), (mut up_r, mut up_w)) =
                        (down.into_split(), up.into_split());
                    let replies = async {
                        let mut buf = vec![0u8; 64 * 1024];
                        while let Ok(n @ 1..) = up_r.read(&mut buf).await {
                            let _ = holds.wait_for(|held| !*held).await;
                            if buf[..n].windows(9).any(|w| w == b"\"resumed\"")
                                && fails.swap(false, Ordering::Relaxed)
                            {
                                holder.send_replace(true);
                                return;
                            }
                            if down_w.write_all(&buf[..n]).await.is_err() {
                                return;
                            }
                        }
                    };
                    tokio::select! {
                        _ = tokio::io::copy(&mut down_r, &mut up_w) => {}
                        _ = replies => {}
                        _ = cuts.changed() => {}
                    }
                });
            }
        });
        Self {
            cut,
            hold,
            fail_attach,
        }
    }

    fn hold(&self, held: bool) {
        self.hold.send_replace(held);
    }

    fn cut(&self) {
        self.cut.send_modify(|n| *n += 1);
    }
}

fn wait(
    cx: &mut TestAppContext,
    desktop: &Entity<Desktop>,
    within: Duration,
    done: impl Fn(&Value) -> bool,
) -> (bool, Value) {
    let deadline = Instant::now() + within;
    loop {
        draw_requested_frames(cx);
        let dump = cx.read(|cx| desktop.read(cx).dump(cx));
        if done(&dump) {
            return (true, dump);
        }
        if Instant::now() >= deadline {
            return (false, dump);
        }
        std::thread::sleep(Duration::from_millis(50));
        cx.executor().advance_clock(Duration::from_millis(50));
    }
}

fn copied_text(dump: &Value) -> &str {
    dump["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|effect| effect["op"] == "copy")
        .and_then(|effect| effect["text"].as_str())
        .unwrap_or_default()
}

/// The shown workstream's `n`th terminal tab, in the order they opened.
fn tab(dump: &Value, n: usize) -> &Value {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|pane| pane["tabs"].as_array().into_iter().flatten())
        .filter(|t| t["kind"] == json!(terminal::TERMINAL))
        .nth(n)
        .map_or(&Value::Null, |t| &t["view"])
}

fn open(cx: &mut TestAppContext, desktop: &Entity<Desktop>, workstream: &str, kind: Kind) {
    let nav = cx.read(|cx| desktop.read(cx).navigation.clone());
    let opened = cx.update(|cx| nav.update(cx, |nav, cx| nav.open_terminal(workstream, kind, cx)));
    assert!(opened, "the workstream is listed, so its tab opens");
    cx.run_until_parked();
}

/// A `commands.ts` command's default chord here, pressed.
fn chord(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) {
    let mac = cfg!(target_os = "macos");
    let cmd = keymap::command(id).expect("a command id");
    let chord = keymap::chords(cmd, mac)[0];
    let os = if mac {
        gpui::OperatingSystem::Mac
    } else {
        gpui::OperatingSystem::Linux
    };
    let k = Keystroke::parse_with_os(&keymap::keystroke(chord, mac), os).expect("a keystroke");
    cx.dispatch_keystroke(window, k);
}

/// Every pid in `file` has exited; a zombie counts, as its PTY is closed.
fn all_gone(file: &std::path::Path, count: usize) -> bool {
    let pids = std::fs::read_to_string(file).unwrap_or_default();
    let pids: Vec<&str> = pids.split_whitespace().collect();
    pids.len() == count
        && pids.iter().all(|pid| {
            let out = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", pid])
                .output()
                .expect("run ps");
            let stat = String::from_utf8_lossy(&out.stdout);
            stat.trim().is_empty() || stat.trim().starts_with('Z')
        })
}

fn lines(tab: &Value, key: &str) -> Vec<String> {
    tab[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(str::to_string))
        .collect()
}

/// The painted grid shows exactly the model's rows, and at least one frame arrived.
fn agrees(tab: &Value) -> bool {
    let (painted, screen) = (lines(tab, "painted"), lines(tab, "screen"));
    tab["frames"].as_u64().unwrap_or(0) > 0 && !screen.is_empty() && painted == screen
}

fn shows(tab: &Value, needle: &str) -> bool {
    lines(tab, "painted").iter().any(|l| l.contains(needle))
}

/// Where the rows differ, for a failed guard.
fn difference(tab: &Value) -> Value {
    let (painted, screen) = (lines(tab, "painted"), lines(tab, "screen"));
    let first = (0..painted.len().max(screen.len()))
        .find(|&i| painted.get(i) != screen.get(i))
        .map(|i| json!({ "row": i, "painted": painted.get(i), "screen": screen.get(i) }));
    json!({ "agrees": painted == screen, "first_difference": first })
}

fn key(cx: &mut TestAppContext, window: AnyWindowHandle, keystroke: &'static str) {
    let k = Keystroke::parse(keystroke).expect("a keystroke");
    cx.dispatch_keystroke(window, k);
}

fn event(cx: &mut TestAppContext, window: AnyWindowHandle, input: PlatformInput) {
    cx.update_window(window, |_, window, cx| {
        window.dispatch_event(input, cx);
    })
    .expect("the window");
}

fn scripts(dump: &Value) -> &Value {
    &dump["shell"]["scripts"]
}

/// The shown workstream's dock.
fn dock(dump: &Value) -> &Value {
    &scripts(dump)["dock"]
}

fn painted(dump: &Value, id: &str) -> bool {
    dump["painted"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|p| p.as_str() == Some(id)))
}

fn bounds(cx: &mut TestAppContext, id: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.run_until_parked();
    cx.read(|cx| Tracker::find(cx, id))
}

/// A tracked element's (width, height), rounded.
fn size_of(cx: &mut TestAppContext, id: &str) -> Value {
    bounds(cx, id).map_or(Value::Null, |b| {
        json!([
            f32::from(b.size.width).round(),
            f32::from(b.size.height).round()
        ])
    })
}

fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> bool {
    let Some(at) = bounds(cx, id).map(|b| b.center()) else {
        return false;
    };
    let clicked = cx
        .update_window(window, |_, window, cx| {
            hyprlayer_desktop::drive::click(window, at, cx)
        })
        .is_ok();
    cx.run_until_parked();
    clicked
}

/// Finder's drop of `paths` on `id`, through the OS file-drop events.
fn drop_on(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: &str,
    paths: Vec<std::path::PathBuf>,
) -> bool {
    let Some(at) = bounds(cx, id).map(|b| b.center()) else {
        return false;
    };
    // The pointer crosses the window before it lets go, as a real drag's does.
    let dropped = cx
        .update_window(window, |_, window, cx| {
            hyprlayer_desktop::drive::hover(window, at, cx);
            hyprlayer_desktop::drive::drop_paths(window, at, paths, cx)
        })
        .is_ok();
    cx.run_until_parked();
    dropped
}

/// Presses `id`'s centre and drags it `dy` down: a nudge starts the drag, then the move.
fn drag_y(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str, dy: f32) -> bool {
    let Some(from) = bounds(cx, id).map(|b| b.center()) else {
        return false;
    };
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    let nudge = point(from.x, from.y + px(dy.signum() * 4.0));
    let to = point(from.x, from.y + px(dy));
    event(
        cx,
        window,
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: from,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
    );
    for position in [nudge, to] {
        event(
            cx,
            window,
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(button),
                modifiers,
            }),
        );
    }
    event(
        cx,
        window,
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: to,
            modifiers,
            click_count: 1,
        }),
    );
    cx.run_until_parked();
    true
}

/// The grid's cell at `(col, row)`, from its painted origin and the view's cell size.
fn cell(cx: &TestAppContext, tab: &Value, col: f32, row: f32) -> gpui::Point<gpui::Pixels> {
    let bounds = cx
        .read(|cx| Tracker::find(cx, "terminal-grid"))
        .expect("the grid is painted");
    let (w, h) = (
        tab["cell"][0].as_f64().unwrap_or(1.0) as f32,
        tab["cell"][1].as_f64().unwrap_or(1.0) as f32,
    );
    point(
        bounds.origin.x + px(w * (col + 0.5)),
        bounds.origin.y + px(h * (row + 0.5)),
    )
}

/// The shown pane's body, under its 40px tab strip.
fn pane_body(cx: &mut TestAppContext, dump: &Value) -> Option<gpui::Bounds<gpui::Pixels>> {
    let pane = dump["painted"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|id| id.starts_with("pane:"))?
        .to_string();
    bounds(cx, &pane)
        .map(|b| gpui::Bounds::from_corners(point(b.left(), b.top() + px(40.0)), b.bottom_right()))
}

/// The gaps from `outer`'s edges to the text grid, `size` cells from where `terminal-grid` starts:
/// left, top, right, bottom.
fn gaps(cx: &mut TestAppContext, outer: gpui::Bounds<gpui::Pixels>, t: &Value) -> Option<[f32; 4]> {
    let g = bounds(cx, "terminal-grid").filter(|g| outer.contains(&g.origin))?;
    let n = |key: &str, i: usize| t[key][i].as_f64().unwrap_or(0.0) as f32;
    let (left, top) = (f32::from(g.left()), f32::from(g.top()));
    Some([
        left - f32::from(outer.left()),
        top - f32::from(outer.top()),
        f32::from(outer.right()) - (left + n("size", 0) * n("cell", 0)),
        f32::from(outer.bottom()) - (top + n("size", 1) * n("cell", 1)),
    ])
}

/// The 8px inset in `outer`, the grid fitted to the box it leaves, and what no whole cell
/// fills split evenly each way. `uneven` and `uneven_rows` say the box leaves over 1px across and
/// down, so a grid left at the inset's corner would fail.
fn padded(cx: &mut TestAppContext, outer: gpui::Bounds<gpui::Pixels>, t: &Value) -> Value {
    let cell = |i: usize| t["cell"][i].as_f64().unwrap_or(1.0) as f32;
    let (w, h) = (
        f32::from(outer.size.width) - 16.0,
        f32::from(outer.size.height) - 16.0,
    );
    let fit = json!([(w / cell(0)).floor() as u64, (h / cell(1)).floor() as u64]);
    let even = gaps(cx, outer, t).is_some_and(|[l, top, r, bottom]| {
        l >= 8.0 && top >= 8.0 && (l - r).abs() <= 1.0 && (top - bottom).abs() <= 1.0
    });
    json!({
        "fit": t["fit"] == fit,
        "even": even,
        "uneven": w % cell(0) > 1.0,
        "uneven_rows": h % cell(1) > 1.0,
    })
}

fn holds(v: &Value) -> bool {
    ["fit", "even", "uneven"]
        .iter()
        .all(|k| v[k] == json!(true))
}

/// The painted row past the agent's marker: a ruler as wide as the PTY.
fn ruler_spans(t: &Value) -> bool {
    let cols = t["size"][0].as_u64().unwrap_or(0) as usize;
    lines(t, "painted")
        .get(1)
        .is_some_and(|row| cols > 0 && row.len() == cols && row.bytes().all(|b| b.is_ascii_digit()))
}

const UTF8: &str = "en_US.UTF-8";

fn lc_vars() -> Vec<std::ffi::OsString> {
    std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| key.to_string_lossy().starts_with("LC_"))
        .collect()
}

/// WHY: the desktop forwards its LANG and LC_* to PTYs, and the IME step's shell echoes UTF-8 only under a UTF-8 locale.
fn rerun_under_utf8() -> bool {
    if std::env::var("LANG").as_deref() == Ok(UTF8) && lc_vars().is_empty() {
        return false;
    }
    let exe = std::env::current_exe().expect("the test binary");
    let mut rerun = std::process::Command::new(exe);
    rerun
        .args(["gpui_terminal::gpui_terminal", "--exact", "--nocapture"])
        .env("LANG", UTF8);
    lc_vars().into_iter().for_each(|key| {
        rerun.env_remove(key);
    });
    let status = rerun.status().expect("rerun gpui_terminal");
    assert!(
        status.success(),
        "gpui_terminal under {UTF8} failed ({status})"
    );
    true
}

#[test]
fn gpui_terminal() {
    if rerun_under_utf8() {
        return;
    }
    // A copy needs a press in its tab, never a press within 5 s of a loaded host's clock.
    terminal::HOLD_USER_GESTURE.store(true, std::sync::atomic::Ordering::Relaxed);
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    sandbox.set_env("LANG", UTF8);
    let mut j = Journey::new("gpui_terminal", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "G5 terminal"));
    let workstream = text(&created, "/item/id");

    let stub = install(&sandbox, "screen-tui", SCREEN_TUI);
    let command = format!("'{}' '{FIXTURE}'", stub.display());
    let terminal = io.handle().block_on(async {
        let (terminal, stream, _events) = client
            .spawn_shell_terminal_stream(command, 120, 40)
            .await
            .expect("spawn the stub");
        // The desktop is the PTY's only viewer from here, so it owns the size.
        let _ = client.cancel_stream(stream).await;
        terminal
    });

    let proxy_dir = sandbox.root.join("proxy");
    let proxy = Proxy::start(
        &io,
        &hyprlayer_server::socket::bind_path(&proxy_dir),
        sandbox.socket(),
    );
    let desktop_dir = sandbox.root.join("desktop");
    let paths = AppPaths {
        config: desktop_dir.join("config"),
        data: desktop_dir.join("data"),
        log: desktop_dir.join("logs"),
    };
    let config = Config::new(
        "ai.brightblock.hyprlayer.e2e".into(),
        paths,
        Some(Target::LocalProfile(proxy_dir)),
    )
    .expect("prepare the desktop's profile");
    let config = settle(config);

    let mut cx = TestAppContext::single();
    cx.executor().allow_parking();
    cx.update(shell::init);
    let mut desktop = None;
    let window = cx.add_window(|window, cx| {
        let view = cx.new(|cx| Desktop::new(config, io.clone(), window, cx));
        desktop = Some(view.clone());
        Root::new(view, window, cx)
    });
    let desktop = desktop.expect("the window builds its root view");
    let any: AnyWindowHandle = window.into();
    j.step("the desktop connects to the sandbox's server");
    let (connected, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && d["lists"]["workstreams"]
                .as_array()
                .is_some_and(|w| w.iter().any(|w| w["key"] == json!(workstream)))
    });
    j.guard("the desktop attaches", connected, json!({}));
    // Narrow enough that the link step's URL wraps.
    cx.simulate_window_resize(any, size(px(1400.0), px(900.0)));
    // The terminal takes the page's width, as before the changes sidebar shared it.
    cx.update(|cx| {
        let nav = desktop.read(cx).navigation.clone();
        nav.update(cx, |n, cx| {
            n.state.changes_hidden = true;
            cx.notify();
        });
    });

    j.step("a tab attaches to the PTY running claude's /effort capture");
    let attach = Kind::Attach {
        terminal: terminal.clone(),
    };
    open(&mut cx, &desktop, &workstream, attach);
    let (drawn, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && shows(t, "Effort ·") && t["size"] == t["fit"]
    });
    let t = tab(&dump, 0);
    j.guard(
        "the painted grid's text is FrameScreen's, picker included",
        drawn,
        json!({ "match": difference(t), "picker": shows(t, "Effort ·") }),
    );
    j.guard(
        "the PTY takes the pane's fit, and this desktop owns the size",
        t["size"] == t["fit"] && t["owner"] == json!(true),
        json!({ "follows_fit": t["size"] == t["fit"], "owner": t["owner"] }),
    );
    let body = pane_body(&mut cx, &dump).expect("the pane is painted");
    let pad = padded(&mut cx, body, t);
    j.guard(
        "the grid fits inside the 8px inset, centred: left gap equals right, top equals bottom",
        holds(&pad),
        pad,
    );
    j.guard(
        "frames are acked once written into the FrameScreen",
        t["acked"].as_u64().unwrap_or(0) > 0,
        json!({ "acked": t["acked"].as_u64().unwrap_or(0) > 0 }),
    );

    j.step("a program's copy with no press in its tab stays off the clipboard");
    io.handle()
        .block_on(client.terminal_write(terminal.clone(), keystrokes("G")))
        .expect("terminal_write");
    // The stub writes the line after the copy, so the copy has been handled once it shows.
    let (sent, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && shows(t, "UNPROMPTED COPY SENT")
    });
    let copies = &tab(&dump, 0)["copies"];
    j.guard(
        "the copy is dropped",
        sent && copies == &json!([]) && copied_text(&dump).is_empty(),
        json!({ "sent": sent, "copies": copies }),
    );

    j.step("typing: j through text input, Enter through ghostty's key encoder");
    key(&mut cx, any, "j");
    let (moved, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && shows(t, "❯ 2. medium")
    });
    key(&mut cx, any, "enter");
    let (chose, dump2) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && shows(t, "Set effort level to medium")
    });
    j.guard(
        "the program read both keys, and the grid shows its answer",
        moved && chose,
        json!({ "moved": difference(tab(&dump, 0)), "chose": difference(tab(&dump2, 0)) }),
    );

    j.step("wide cells and an emoji row paint at their columns");
    key(&mut cx, any, "shift-e");
    let (wide, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && shows(t, "Option one")
    });
    j.guard(
        "the emoji row matches",
        wide,
        json!({ "match": difference(tab(&dump, 0)) }),
    );

    j.step("a click opens a URL that wraps across rows");
    key(&mut cx, any, "u");
    let (printed, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && shows(t, "see https://example.com/")
    });
    let t = tab(&dump, 0).clone();
    let row = lines(&t, "painted")
        .iter()
        .position(|l| l.starts_with("see https://"))
        .unwrap_or(0) as f32;
    let wrapped = lines(&t, "painted")
        .get(row as usize + 1)
        .is_some_and(|l| l.starts_with("aaaa"));
    // On the row the URL wrapped onto.
    let at = cell(&cx, &t, 10.0, row + 1.0);
    // The capture tracks the mouse, so Shift keeps the click ours.
    let modifiers = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    for input in [
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: 1,
        }),
    ] {
        event(&mut cx, any, input);
    }
    cx.run_until_parked();
    let url = format!("https://example.com/{}", "a".repeat(150));
    // Links go through the effects seam, whose recorder holds them in a test.
    let opened = cx
        .read(hyprlayer_desktop::effects::dump)
        .as_array()
        .and_then(|e| {
            e.iter()
                .rev()
                .find(|e| e["op"] == json!("openUrl"))
                .cloned()
        })
        .and_then(|e| e["url"].as_str().map(str::to_string));
    j.guard(
        "the whole URL opens, both rows of it",
        printed && wrapped && opened.as_deref() == Some(url.as_str()),
        json!({ "printed": printed, "wrapped": wrapped, "opened_whole_url": opened.as_deref() == Some(url.as_str()) }),
    );

    j.step("the window narrows, and the PTY follows the new fit");
    let before = tab(&dump, 0)["size"].clone();
    cx.simulate_window_resize(any, size(px(900.0), px(600.0)));
    let (resized, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        t["size"] != before && t["size"] == t["fit"] && agrees(t) && {
            let s = &t["size"];
            shows(t, &format!("Effort · {}x{}", s[0], s[1]))
        }
    });
    j.guard(
        "the program repainted at the new size, and the grid shows it",
        resized,
        json!({ "match": difference(tab(&dump, 0)) }),
    );

    j.step("another desktop takes the size, and this one paints at it and offers to take it back");
    let other = io.handle().block_on(server.connect());
    let other_stream = io.handle().block_on(async {
        let attached = other
            .terminal_attach_stream(terminal.clone(), None)
            .await
            .expect("attach the other desktop")
            .expect("a live terminal");
        let (stream, mut events) = (attached.stream_id, attached.events);
        let acks = other.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if let TerminalEvent::Output {
                    frame: Some(seq), ..
                } = event
                {
                    let _ = acks.terminal_frame_ack(stream, seq).await;
                }
            }
        });
        other
            .terminal_resize(terminal.clone(), 90, 30)
            .await
            .expect("the other desktop's fit");
        other
            .terminal_take_size(terminal.clone())
            .await
            .expect("the other desktop takes the size");
        stream
    });
    let (yielded, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        t["owner"] == json!(false)
            && t["size"] == json!([90, 30])
            && agrees(t)
            && shows(t, "Effort · 90x30")
    });
    let offered = cx.read(|cx| Tracker::find(cx, "terminal-take-size"));
    j.guard(
        "it paints the other desktop's 90x30 and shows Use this window's size",
        yielded && offered.is_some(),
        json!({ "match": difference(tab(&dump, 0)), "offered": offered.is_some() }),
    );
    if let Some(button) = offered {
        cx.update_window(any, |_, window, cx| {
            hyprlayer_desktop::drive::click(window, button.center(), cx)
        })
        .expect("the window");
    }
    let (took, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        t["owner"] == json!(true) && t["size"] == t["fit"] && agrees(t)
    });
    j.guard(
        "the click takes the size back at this pane's fit",
        took,
        json!({ "match": difference(tab(&dump, 0)), "owner": tab(&dump, 0)["owner"] }),
    );
    let _ = io.handle().block_on(other.cancel_stream(other_stream));

    j.step("300 lines go into history; the wheel and Shift+PageUp scroll back through it");
    key(&mut cx, any, "shift-l");
    let (scrolled_in, now) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && shows(t, "history line 2") && t["history"].as_u64().unwrap_or(0) >= 200
    });
    let bottom = tab(&now, 0)["viewportTop"].as_u64().unwrap_or(0);
    let at = cell(&cx, tab(&now, 0), 5.0, 5.0);
    event(
        &mut cx,
        any,
        PlatformInput::Scroll(ScrollEvent {
            position: at,
            delta: ScrollDelta::Lines(point(0.0, 10.0)),
            // The capture tracks the mouse, so the wheel is the program's unless Shift keeps it ours.
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            ..Default::default()
        }),
    );
    let (wheeled, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && t["viewportTop"].as_u64().unwrap_or(u64::MAX) < bottom
    });
    let top = tab(&dump, 0)["viewportTop"].as_u64().unwrap_or(0);
    key(&mut cx, any, "shift-pageup");
    let (paged, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t) && t["viewportTop"].as_u64().unwrap_or(u64::MAX) < top
    });
    j.guard(
        "scrolled back, the grid paints the history rows the model holds there",
        scrolled_in && wheeled && paged,
        json!({ "history": scrolled_in, "wheel": wheeled, "page": paged, "match": difference(tab(&dump, 0)) }),
    );

    j.step("a Shift-drag selects history text past the program's mouse mode, and the copy key copies it");
    let t = tab(&dump, 0).clone();
    let row = lines(&t, "painted")
        .iter()
        .position(|l| l.starts_with("history line"))
        .unwrap_or(0) as f32;
    let (from, to) = (cell(&cx, &t, 0.0, row), cell(&cx, &t, 16.0, row));
    let button = MouseButton::Left;
    let tracking = t["mouseTracking"] == json!(true);
    let modifiers = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    event(
        &mut cx,
        any,
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: from,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
    );
    event(
        &mut cx,
        any,
        PlatformInput::MouseMove(MouseMoveEvent {
            position: to,
            pressed_button: Some(button),
            modifiers,
        }),
    );
    event(
        &mut cx,
        any,
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: to,
            modifiers,
            click_count: 1,
        }),
    );
    let copy = if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-shift-c"
    };
    key(&mut cx, any, copy);
    let (_, dump) = wait(&mut cx, &desktop, Duration::from_secs(2), |_| true);
    let selected = tab(&dump, 0)["selection"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let clipboard = copied_text(&dump);
    j.guard(
        "the selection is one history row's start, and it is what was copied",
        tracking && selected.starts_with("history line") && clipboard == selected,
        json!({ "program_tracks_mouse": tracking, "selected_history": selected.starts_with("history line"), "copied": clipboard == selected }),
    );

    j.step("the program copies with OSC 52 right after a key press");
    key(&mut cx, any, "shift-end");
    key(&mut cx, any, "shift-c");
    // Painted, as the next step hides this tab and a hidden tab doesn't repaint.
    let (copied, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 0);
        agrees(t)
            && t["copies"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c == "copied by the program"))
    });
    let clipboard = copied_text(&dump);
    j.guard(
        "the size owner's copy lands on the clipboard",
        copied && clipboard == "copied by the program",
        json!({ "copied": copied, "clipboard": clipboard }),
    );

    j.step("a shell tab on the workstream runs pasted text");
    let shell = Kind::Shell {
        workstream: workstream.clone(),
    };
    open(&mut cx, &desktop, &workstream, shell);
    let (_, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        tab(d, 1)["frames"].as_u64().unwrap_or(0) > 0
    });
    cx.write_to_clipboard(ClipboardItem::new_string(
        "echo G5_$((40 + 2))_PASTED".into(),
    ));
    let paste = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-shift-v"
    };
    key(&mut cx, any, paste);
    // A shell with bracketed paste on holds the line until Enter.
    key(&mut cx, any, "enter");
    let (ran, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 1);
        agrees(t) && shows(t, "G5_42_PASTED")
    });
    let t = tab(&dump, 1);
    j.guard(
        "the shell ran the paste, and its grid matches",
        ran && t["kind"] == json!("shell"),
        json!({ "match": difference(t), "kind": t["kind"] }),
    );

    j.step("IME: a composition paints as preedit, and its commit reaches the shell");
    let shell = cx
        .read(|cx| terminal::active(desktop.read(cx).navigation.read(cx)))
        .expect("the shell tab");
    for k in ["e", "c", "h", "o", "space"] {
        key(&mut cx, any, k);
    }
    cx.update_window(any, |_, window, cx| {
        shell.update(cx, |v, cx| {
            v.replace_and_mark_text_in_range(None, "にほん", None, window, cx)
        })
    })
    .expect("the window");
    let (composing, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        tab(d, 1)["preedit"] == json!("にほん")
    });
    cx.update_window(any, |_, window, cx| {
        shell.update(cx, |v, cx| {
            v.replace_text_in_range(None, "日本", window, cx)
        })
    })
    .expect("the window");
    key(&mut cx, any, "enter");
    let (committed, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 1);
        agrees(t)
            && t["preedit"].is_null()
            && lines(t, "painted").iter().any(|l| l.trim() == "日本")
    });
    j.guard(
        "the preedit shows while composing, and the shell echoes the committed text",
        composing && committed,
        json!({ "composing": composing, "committed": committed, "match": difference(tab(&dump, 1)) }),
    );

    j.step("keys follow the program's kitty flags and modifyOtherKeys, which frames carry");
    // Reads keys raw until a second's gap and prints them as hex, per mode.
    const READ_KEYS: &str = r#"read_keys() {
  stty min 1 time 0; got=$(dd bs=64 count=1 2>/dev/null | od -An -tx1)
  stty min 0 time 10
  while c=$(dd bs=64 count=1 2>/dev/null | od -An -tx1); [ -n "$c" ]; do got="$got$c"; done
  printf '%s' "$got" | tr -d ' \n'
}
"#;
    let probe = sandbox.root.join("keys.sh");
    std::fs::write(
        &probe,
        READ_KEYS.to_string()
            + r#"stty raw -echo
printf '\033[>1u'; printf 'KITTY_READY\r\n'; printf 'KITTY %s\r\n' "$(read_keys)"
printf '\033[<u\033[>4;2m'; printf 'OTHER_READY\r\n'; printf 'OTHER %s\r\n' "$(read_keys)"
printf '\033[>4m'; printf 'LEGACY_READY\r\n'; printf 'LEGACY %s\r\n' "$(read_keys)"
stty sane
"#,
    )
    .expect("write the key probe");
    cx.write_to_clipboard(ClipboardItem::new_string(format!(
        "sh '{}'",
        probe.display()
    )));
    key(&mut cx, any, paste);
    key(&mut cx, any, "enter");
    let mut ready = Vec::new();
    for (banner, mode, keys) in [
        ("KITTY_READY", (1, false), &["escape", "ctrl-shift-x"][..]),
        ("OTHER_READY", (0, true), &["ctrl-;", "ctrl-shift-x"][..]),
        ("LEGACY_READY", (0, false), &["ctrl-shift-x"][..]),
    ] {
        let (up, _) = wait(&mut cx, &desktop, SETTLE, |d| {
            let t = tab(d, 1);
            shows(t, banner)
                && t["kittyFlags"] == json!(mode.0)
                && t["modifyOtherKeys"] == json!(mode.1)
        });
        ready.push(up);
        for &k in keys {
            key(&mut cx, any, k);
        }
    }
    let (read, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 1);
        agrees(t) && shows(t, "LEGACY ")
    });
    let heard = |label: &str| {
        lines(tab(&dump, 1), "painted")
            .iter()
            .find_map(|l| l.trim().strip_prefix(label).map(str::to_string))
            .unwrap_or_default()
    };
    let (kitty, other, legacy) = (heard("KITTY "), heard("OTHER "), heard("LEGACY "));
    j.guard(
        "Esc and Ctrl+Shift+X go out as CSI u under kitty; Ctrl+; and Ctrl+Shift+X as CSI 27 under modifyOtherKeys 2",
        ready.iter().all(|&r| r)
            && read
            // CSI 27 u, CSI 120;6 u
            && kitty == "1b5b3237751b5b3132303b3675"
            // CSI 27;5;59 ~, CSI 27;6;88 ~
            && other == "1b5b32373b353b35397e1b5b32373b363b38387e"
            && !legacy.is_empty(),
        json!({ "ready": ready, "kitty": kitty, "other": other, "legacy": legacy }),
    );

    j.step("a paste that rebuilds the end marker once one is stripped stays inside the bracket");
    let probe = sandbox.root.join("paste.sh");
    std::fs::write(
        &probe,
        READ_KEYS.to_string()
            + r#"stty raw -echo
printf '\033[?2004h'; printf 'PASTE_READY\r\n'; printf 'PASTE %s\r\n' "$(read_keys)"
printf '\033[?2004l'; stty sane
"#,
    )
    .expect("write the paste probe");
    cx.write_to_clipboard(ClipboardItem::new_string(format!(
        "sh '{}'",
        probe.display()
    )));
    key(&mut cx, any, paste);
    key(&mut cx, any, "enter");
    let (up, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        shows(tab(d, 1), "PASTE_READY")
    });
    cx.write_to_clipboard(ClipboardItem::new_string("\x1b[20\x1b[201~1~".into()));
    key(&mut cx, any, paste);
    let (read, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 1);
        agrees(t) && shows(t, "PASTE ")
    });
    let pasted = lines(tab(&dump, 1), "painted")
        .iter()
        .find_map(|l| l.trim().strip_prefix("PASTE ").map(str::to_string))
        .unwrap_or_default();
    j.guard(
        "the PTY reads one CSI 200~, the text with its ESCs dropped, then the only CSI 201~",
        up && read
            // CSI 200~, "[20[201~1~", CSI 201~
            && pasted == "1b5b3230307e5b32305b3230317e317e1b5b3230317e",
        json!({ "ready": up, "pasted": pasted }),
    );

    j.step(
        "files dropped from Finder paste their escaped paths, uploaded first for a remote server",
    );
    let probe = sandbox.root.join("drop.sh");
    std::fs::write(
        &probe,
        READ_KEYS.to_string()
            + r#"stty raw -echo
printf '\033[?2004h'; printf '%s_READY\r\n' "$2"; read_keys > "$1"; printf '%s_DONE\r\n' "$2"
printf '\033[?2004l'; stty sane
"#,
    )
    .expect("write the drop probe");
    let notes = sandbox.root.join("notes.txt");
    let shot = sandbox.root.join("drop it (1).png");
    std::fs::write(&notes, "dropped\n").expect("write the dropped file");
    let pixel =
        hyprlayer_client::attachments::encode_png(1, 1, &[0, 0, 255, 255]).expect("encode a pixel");
    std::fs::write(&shot, &pixel).expect("write the dropped image");
    let mut probe_drop = |label: &str, paths: Vec<std::path::PathBuf>| -> Option<String> {
        let out = sandbox.root.join(format!("{label}.hex"));
        cx.write_to_clipboard(ClipboardItem::new_string(format!(
            "sh '{}' '{}' {label}",
            probe.display(),
            out.display()
        )));
        key(&mut cx, any, paste);
        key(&mut cx, any, "enter");
        let ready = format!("{label}_READY");
        wait(&mut cx, &desktop, SETTLE, |d| shows(tab(d, 1), &ready))
            .0
            .then_some(())?;
        drop_on(&mut cx, any, "terminal-grid", paths).then_some(())?;
        let done = format!("{label}_DONE");
        wait(&mut cx, &desktop, SETTLE, |d| shows(tab(d, 1), &done))
            .0
            .then_some(())?;
        let hex = std::fs::read_to_string(&out).ok()?;
        let bytes = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
            .ok()?;
        String::from_utf8(bytes).ok()
    };
    let local = probe_drop("LOCAL", vec![notes.clone(), shot.clone()]);
    let root = sandbox.root.display().to_string();
    j.guard(
        "a local drop is one bracketed paste of both paths, backslash-escaped and space-separated",
        local.as_deref()
            == Some(&*format!(
                "\x1b[200~{root}/notes.txt {root}/drop\\ it\\ \\(1\\).png\x1b[201~"
            )),
        json!({ "bracketed": local.as_deref().is_some_and(|l| l.starts_with("\x1b[200~") && l.ends_with("\x1b[201~")) }),
    );
    terminal::UPLOAD_DROPS.store(true, std::sync::atomic::Ordering::Relaxed);
    let remote = probe_drop("REMOTE", vec![shot.clone()]);
    terminal::UPLOAD_DROPS.store(false, std::sync::atomic::Ordering::Relaxed);
    let stored = remote
        .as_deref()
        .and_then(|r| r.strip_prefix("\x1b[200~")?.strip_suffix("\x1b[201~"))
        .map(|quoted| {
            let mut escaped = false;
            quoted
                .chars()
                .filter(|&c| {
                    let keep = escaped || c != '\\';
                    escaped = !escaped && c == '\\';
                    keep
                })
                .collect::<String>()
        })
        .map(std::path::PathBuf::from);
    let landed = stored.as_ref().is_some_and(|p| {
        p != &shot
            && p.components().any(|c| c.as_os_str() == "attachments")
            && std::fs::read(p).is_ok_and(|b| b == pixel)
    });
    j.guard(
        "a remote drop uploads the file and pastes the stored attachment's path",
        landed,
        json!({ "pasted": remote.is_some(), "landed": landed }),
    );

    j.step("the link drops; on reconnect both tabs reattach from their history counts");
    let before: Vec<u64> = (0..2)
        .map(|n| tab(&dump, n)["attaches"].as_u64().unwrap_or(0))
        .collect();
    proxy.cut();
    let (lost, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["connection"]["state"] == json!("lost")
    });
    let (back, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["connection"]["state"] == json!("connected")
            && (0..2).all(|n| {
                let t = tab(d, n);
                t["attaches"].as_u64().unwrap_or(0) > before[n] && agrees(t)
            })
    });
    let resumed = (0..2).all(|n| tab(&dump, n)["resumes"].as_u64().unwrap_or(0) >= 1);
    for k in [
        "e", "c", "h", "o", "space", "shift-r", "e", "s", "u", "m", "e", "d", "enter",
    ] {
        key(&mut cx, any, k);
    }
    let (typed, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 1);
        agrees(t) && lines(t, "painted").iter().any(|l| l.trim() == "Resumed")
    });
    j.guard(
        "both tabs resume without a reset, and the shell takes input on the new connection",
        lost && back && resumed && typed,
        json!({ "lost": lost, "back": back, "resumed": resumed, "typed": typed, "match": difference(tab(&dump, 1)) }),
    );

    j.step("a reattach that fails keeps the shell's scrollback, and where it is scrolled to");
    for k in ["s", "e", "q", "space", "3", "0", "0", "0", "enter"] {
        key(&mut cx, any, k);
    }
    let (printed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 1);
        shows(t, "3000") && t["history"].as_u64().unwrap_or(0) > 2000
    });
    key(&mut cx, any, "shift-pageup");
    let (scrolled, before) = wait(&mut cx, &desktop, SETTLE, |d| {
        agrees(tab(d, 1)) && !shows(tab(d, 1), "3000")
    });
    let before = tab(&before, 1);
    proxy.fail_attach.store(true, Ordering::Relaxed);
    proxy.cut();
    let (failed, down) = wait(&mut cx, &desktop, SETTLE, |d| !tab(d, 1)["error"].is_null());
    for _ in 0..3 {
        draw_requested_frames(&mut cx);
    }
    proxy.hold(false);
    let (back, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 1);
        t["attaches"].as_u64() > before["attaches"].as_u64()
            && t["frames"].as_u64() > tab(&down, 1)["frames"].as_u64()
            && agrees(t)
    });
    let after = tab(&dump, 1);
    let kept = after["history"].as_u64() >= before["history"].as_u64();
    let still = after["painted"] == before["painted"];
    j.guard(
        "no line of its history goes, and the same rows show",
        printed && scrolled && failed && back && kept && still,
        json!({ "failed": failed, "back": back, "kept": kept, "still": still }),
    );

    j.step("an agent tab launches the engine's CLI in a PTY");
    let agent_pids = sandbox.root.join("agent-pids");
    let engine = install(
        &sandbox,
        "g5-agent",
        // A ruler under the marker, as wide as the PTY and redrawn on every resize.
        &format!(
            r#"#!/usr/bin/env bash
echo $$ >> '{}'
draw() {{
  cols=$(stty size | cut -d' ' -f2); ruler=''
  for ((c = 1; c <= cols; c++)); do ruler+=$((c % 10)); done
  printf '\033[H\033[2JG5_AGENT_PTY\r\n%s' "$ruler"
}}
trap draw WINCH
draw
while :; do sleep 600 & wait $!; done
"#,
            agent_pids.display()
        ),
    );
    io.handle()
        .block_on(set_engine(&mut j, &client, DEFAULT_ENGINE_ID, &engine, &[]));
    let agent = Kind::Agent {
        workstream: workstream.clone(),
        engine: DEFAULT_ENGINE_ID.into(),
    };
    open(&mut cx, &desktop, &workstream, agent);
    let (agent, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 2);
        agrees(t) && shows(t, "G5_AGENT_PTY") && t["size"] == t["fit"]
    });
    j.guard(
        "the engine's CLI paints in the tab at the pane's fit",
        agent && tab(&dump, 2)["kind"] == json!("agent"),
        json!({ "match": difference(tab(&dump, 2)), "kind": tab(&dump, 2)["kind"] }),
    );
    // The user's report was at 1400x860; 1180x620 is the narrow parity size.
    let mut pads = serde_json::Map::new();
    let mut fit = Value::Null;
    for (w, h) in [(1400.0, 900.0), (1400.0, 860.0), (1180.0, 620.0)] {
        cx.simulate_window_resize(any, size(px(w), px(h)));
        let (_, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
            let t = tab(d, 2);
            t["fit"] != fit && t["size"] == t["fit"] && ruler_spans(t)
        });
        let t = tab(&dump, 2);
        fit = t["fit"].clone();
        let body = pane_body(&mut cx, &dump).expect("the pane is painted");
        let mut pad = padded(&mut cx, body, t);
        pad["ruler"] = json!(ruler_spans(t));
        pads.insert(format!("{w}x{h}"), pad);
    }
    j.guard(
        "the agent's full-width ruler sits centred inside the 8px inset at each size",
        pads.values().all(|p| {
            p["fit"] == json!(true) && p["even"] == json!(true) && p["ruler"] == json!(true)
        }) && pads.values().any(|p| p["uneven"] == json!(true))
            && pads.values().any(|p| p["uneven_rows"] == json!(true)),
        Value::Object(pads),
    );
    cx.simulate_window_resize(any, size(px(1400.0), px(900.0)));
    wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 2);
        t["fit"] != fit && t["size"] == t["fit"]
    });

    j.step("a script tab runs the project's Run script, and an attach tab shows the same run");
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                setup: String::new(),
                run: "printf 'G5_SCRIPT_READY\\n'; exec sleep 600".into(),
                archive: String::new(),
                check: None,
            },
        ))
        .expect("set_scripts");
    let script = Kind::Script {
        workstream: workstream.clone(),
        kind: ScriptKind::Run,
    };
    open(&mut cx, &desktop, &workstream, script);
    let (ran, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 3);
        agrees(t) && shows(t, "G5_SCRIPT_READY")
    });
    let first = tab(&dump, 3)["terminalId"].clone();
    let attach = Kind::Attach {
        terminal: first.as_str().unwrap_or_default().to_string(),
    };
    open(&mut cx, &desktop, &workstream, attach);
    let (again, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 4);
        agrees(t) && shows(t, "G5_SCRIPT_READY")
    });
    let same = !first.is_null() && tab(&dump, 4)["terminalId"] == first;
    j.guard(
        "the script's output paints, and the attach tab shows the same run",
        ran && again && same,
        json!({ "ran": ran, "again": again, "same_terminal": same }),
    );

    j.step("terminal chords go through the shell's keymap, from inside a terminal tab");
    let before = tab(&dump, 4).clone();
    chord(&mut cx, any, "terminal.zoomIn");
    let (bigger, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 4);
        t["fontSize"] == json!(13.0)
            && d["zoom"]["terminalFontSize"] == json!(13)
            && t["size"] == t["fit"]
            && t["size"] != before["size"]
    });
    chord(&mut cx, any, "terminal.zoomReset");
    let (reset, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 4);
        t["fontSize"] == json!(12.0)
            && d["zoom"]["terminalFontSize"] == json!(12)
            && t["size"] == before["size"]
    });
    let shell = Kind::Shell {
        workstream: workstream.clone(),
    };
    open(&mut cx, &desktop, &workstream, shell);
    let (opened, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        tab(d, 5)["kind"] == json!("shell") && tab(d, 5)["frames"].as_u64().unwrap_or(0) > 0
    });
    for k in [
        "e", "c", "h", "o", "space", "shift-c", "h", "o", "r", "d", "enter",
    ] {
        key(&mut cx, any, k);
    }
    let (focused, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        lines(tab(d, 5), "painted")
            .iter()
            .any(|l| l.trim() == "Chord")
    });
    j.guard(
        "zoom steps every terminal's font and refits it; a new shell tab takes focus",
        bigger && reset && opened && focused,
        json!({ "zoomed": bigger, "reset": reset, "opened": opened, "focused": focused }),
    );

    j.step("Escape in a focused terminal reaches the program and leaves an open drawer alone");
    let shell_pty = text(
        tab(&cx.read(|cx| desktop.read(cx).dump(cx)), 5),
        "/terminalId",
    )
    .to_string();
    cx.simulate_window_resize(any, size(px(800.0), px(900.0)));
    let (narrowed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["narrow"] == json!(true)
    });
    chord(&mut cx, any, "view.toggleChangesSidebar");
    let (over_page, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["drawer"] == json!("diff")
    });
    // `cat -v` prints what it reads, so the escape shows as `^[`.
    io.handle()
        .block_on(client.terminal_write(shell_pty.clone(), keystrokes("echo ESCREADY; cat -v\n")))
        .expect("start cat");
    let (ready, _) = wait(&mut cx, &desktop, SETTLE, |d| shows(tab(d, 5), "ESCREADY"));
    key(&mut cx, any, "escape");
    key(&mut cx, any, "enter");
    let (reached, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 5);
        shows(t, "^[") && agrees(t) && d["shell"]["drawer"] == json!("diff")
    });
    // Off the terminal the same Escape closes it, as the webview's own handler does.
    let shell_focus = cx.read(|cx| desktop.read(cx).navigation.clone());
    let focus_shell = |cx: &mut TestAppContext| {
        cx.update_window(any, |_, window, cx| {
            let focus = shell_focus.read(cx).focus_handle(cx);
            window.focus(&focus, cx)
        })
        .expect("the window");
    };
    focus_shell(&mut cx);
    key(&mut cx, any, "escape");
    let (closed, d) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["drawer"].is_null()
    });
    // An overlay takes focus, as the webview's palettes trap it, so Escape is the overlay's and
    // the program never hears it: the next line `cat` reads is only what was typed into it. The
    // action goes to the window, since `search.open`'s own chord is one the program would take.
    click(&mut cx, any, "terminal-grid");
    let search = (keymap::command("search.open").expect("a command id").action)();
    cx.update_window(any, |_, window, cx| window.dispatch_action(search, cx))
        .expect("the window");
    let (searching, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        !d["shell"]["overlay"].is_null()
    });
    key(&mut cx, any, "escape");
    let (dismissed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["overlay"].is_null()
    });
    click(&mut cx, any, "terminal-grid");
    for k in ["shift-o", "shift-k", "enter"] {
        key(&mut cx, any, k);
    }
    // A leaked escape would sit in the line ahead of OK, which `cat -v` would print as `^[OK`.
    let (quiet, after) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 5);
        agrees(t) && lines(t, "painted").iter().any(|l| l.trim() == "OK")
    });
    io.handle()
        .block_on(client.terminal_write(shell_pty, keystrokes("\u{4}")))
        .expect("end cat");
    cx.simulate_window_resize(any, size(px(1400.0), px(900.0)));
    // Narrowing refits every terminal, so the next step reads its baseline from a settled fit.
    let (refit, back) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 5);
        d["shell"]["narrow"] == json!(false) && t["size"] == t["fit"]
    });
    j.guard(
        "the program takes the escape and the drawer stays; off the terminal it closes the drawer, and an overlay's Escape reaches no program",
        narrowed && over_page && ready && reached && closed && searching && dismissed && quiet && refit,
        json!({
            "drawerAfterEscape": "diff",
            "escaped": shows(tab(&d, 5), "^["),
            "drawerOffTerminal": d["shell"]["drawer"],
            "leakedAfterOverlay": lines(tab(&after, 5), "painted")
                .iter()
                .filter(|l| l.trim() == "^[OK")
                .count(),
            "refit": tab(&back, 5)["size"].clone(),
        }),
    );

    // `runCommand` runs the handler registered last, and a layer registers one when it opens, so
    // Escape takes the layer raised most recently and leaves the one under it.
    j.step("Escape closes the layer opened last, whether that is the drawer or an overlay");
    let open_search = |cx: &mut TestAppContext| {
        let search = (keymap::command("search.open").expect("a command id").action)();
        cx.update_window(any, |_, window, cx| window.dispatch_action(search, cx))
            .expect("the window");
    };
    cx.simulate_window_resize(any, size(px(800.0), px(900.0)));
    let (narrow_again, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["narrow"] == json!(true)
    });
    focus_shell(&mut cx);
    chord(&mut cx, any, "view.toggleChangesSidebar");
    let (drawer_under, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["drawer"] == json!("diff")
    });
    // The overlay traps focus, so this Escape is the focused field's, which the shell captures.
    open_search(&mut cx);
    let (over_drawer, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        !d["shell"]["overlay"].is_null()
    });
    key(&mut cx, any, "escape");
    let (overlay_went, kept) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["overlay"].is_null() && d["shell"]["drawer"] == json!("diff")
    });
    key(&mut cx, any, "escape");
    let (drawer_alone, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["drawer"].is_null()
    });
    // The other way round: the chord carries a modifier, so the overlay's field never takes it.
    open_search(&mut cx);
    let (overlay_under, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        !d["shell"]["overlay"].is_null()
    });
    chord(&mut cx, any, "view.toggleChangesSidebar");
    let (drawer_over, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["drawer"] == json!("diff")
    });
    key(&mut cx, any, "escape");
    let (drawer_went, stayed) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["drawer"].is_null() && !d["shell"]["overlay"].is_null()
    });
    key(&mut cx, any, "escape");
    let (overlay_last, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["overlay"].is_null()
    });
    cx.simulate_window_resize(any, size(px(1400.0), px(900.0)));
    // Narrowing refits every terminal, so the next step reads its baseline from a settled fit.
    let (rewidened, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 5);
        d["shell"]["narrow"] == json!(false) && t["size"] == t["fit"]
    });
    j.guard(
        "an overlay raised over the drawer takes Escape and the drawer stays; a drawer raised \
         over the overlay takes the next one, and the overlay goes with the one after",
        narrow_again
            && drawer_under
            && over_drawer
            && overlay_went
            && drawer_alone
            && overlay_under
            && drawer_over
            && drawer_went
            && overlay_last
            && rewidened,
        json!({
            "drawerUnderTheOverlay": kept["shell"]["drawer"],
            "overlayUnderTheDrawer": stayed["shell"]["overlay"]["kind"],
        }),
    );

    j.step("Appearance's terminal font size refits every terminal's text");
    let nav = cx.read(|cx| desktop.read(cx).navigation.clone());
    let set_size = |cx: &mut TestAppContext, size: u8| {
        cx.update(|cx| {
            nav.update(cx, |n, cx| {
                n.set_appearance(|a| a.terminal_font_size = size, cx)
            })
        })
    };
    // The shell tab terminal.open just showed; a hidden tab re-measures once it paints.
    let shown = tab(&cx.read(|cx| desktop.read(cx).dump(cx)), 5).clone();
    set_size(&mut cx, 16);
    let (grown, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 5);
        t["fontSize"] == json!(16.0) && t["size"] == t["fit"] && t["size"] != shown["size"]
    });
    set_size(&mut cx, 12);
    let (back, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 5);
        t["fontSize"] == json!(12.0) && t["size"] == shown["size"]
    });
    j.guard(
        "a larger size grows the tab's cells and refits it; the default restores its size",
        grown && back,
        json!({ "grown": grown, "restored": back }),
    );

    j.step("scripts.run stops the running Run script, from the shell's own focus");
    cx.update_window(any, |_, window, cx| {
        let focus = nav.read(cx).focus_handle(cx);
        window.focus(&focus, cx)
    })
    .expect("the window");
    chord(&mut cx, any, "scripts.run");
    let (stopped, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        !tab(d, 3)["exited"].is_null()
    });
    j.guard(
        "the Run tab's script exits",
        stopped,
        json!({ "stopped": stopped }),
    );

    j.step("switching tabs moves focus: the shown terminal types, a hidden one takes no chord");
    chord(&mut cx, any, "tab.select3");
    for k in [
        "e", "c", "h", "o", "space", "shift-b", "a", "c", "k", "enter",
    ] {
        key(&mut cx, any, k);
    }
    let (typed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        lines(tab(d, 1), "painted")
            .iter()
            .any(|l| l.trim() == "Back")
    });
    // To the agent tab, which takes no focus, so the shell's chords land.
    chord(&mut cx, any, "tab.select1");
    chord(&mut cx, any, "view.toggleProjectSidebar");
    let (collapsed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["sidebarCollapsed"] == json!(true)
    });
    chord(&mut cx, any, "tab.selectLast");
    chord(&mut cx, any, "tab.close");
    let (closed, _) = wait(&mut cx, &desktop, SETTLE, |d| tab(d, 5).is_null());
    // The previous terminal is shown and focused now, and ctrl+b would be its program's (xterm's
    // ctrl+letter); ctrl+1 is the app's everywhere.
    chord(&mut cx, any, "tab.select1");
    chord(&mut cx, any, "view.toggleProjectSidebar");
    let (restored, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["sidebarCollapsed"] == json!(false)
    });
    j.guard(
        "the reselected shell takes typing; sidebar chords work from the agent tab, and tab chords after a close",
        typed && collapsed && closed && restored,
        json!({ "typed": typed, "collapsed": collapsed, "closed": closed, "restored": restored }),
    );

    j.step("closing an agent tab ends its PTY on the server");
    let dump = cx.read(|cx| desktop.read(cx).dump(cx));
    let agent_terminal = text(tab(&dump, 2), "/terminalId");
    chord(&mut cx, any, "tab.select4");
    chord(&mut cx, any, "tab.close");
    let (closed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        tab(d, 2)["kind"] != json!("agent") && all_gone(&agent_pids, 1)
    });
    let attachable = io
        .handle()
        .block_on(client.terminal_attach_stream(agent_terminal.clone(), None))
        .expect("terminal_attach_stream")
        .is_some();
    j.guard(
        "the agent's process exits, and the server has no terminal to attach",
        closed && !attachable,
        json!({ "closed": closed, "attachable": attachable }),
    );

    j.step("closing an agent tab while its PTY opens ends that PTY too");
    let agent = Kind::Agent {
        workstream: workstream.clone(),
        engine: DEFAULT_ENGINE_ID.into(),
    };
    // The server's replies wait at the proxy, so the PTY runs before the tab hears it opened.
    proxy.hold(true);
    open(&mut cx, &desktop, &workstream, agent);
    let (running, dump) = wait(&mut cx, &desktop, SETTLE, |_| {
        std::fs::read_to_string(&agent_pids).is_ok_and(|p| p.split_whitespace().count() == 2)
    });
    let in_flight =
        tab(&dump, 4)["kind"] == json!("agent") && tab(&dump, 4)["terminalId"].is_null();
    chord(&mut cx, any, "tab.close");
    let (closed, _) = wait(&mut cx, &desktop, SETTLE, |d| tab(d, 4).is_null());
    proxy.hold(false);
    let (gone, _) = wait(&mut cx, &desktop, SETTLE, |_| all_gone(&agent_pids, 2));
    j.guard(
        "the PTY runs and the tab closes before its open replies; once it does, the PTY exits",
        running && in_flight && closed && gone,
        json!({ "running": running, "in_flight": in_flight, "closed": closed, "gone": gone }),
    );

    j.step("a restored shell whose PTY ended opens a fresh one");
    let nav = cx.read(|cx| desktop.read(cx).navigation.clone());
    let spec = TabSpec {
        kind: terminal::TERMINAL.into(),
        key: Some(format!("shell@{agent_terminal}")),
        title: "Shell".into(),
        ..Default::default()
    };
    cx.update(|cx| nav.update(cx, |nav, cx| nav.open_tab(&workstream, spec, cx)))
        .expect("the workstream is listed");
    let (fresh, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 4);
        t["frames"].as_u64().unwrap_or(0) > 0
            && t["terminalId"]
                .as_str()
                .is_some_and(|id| id != agent_terminal)
    });
    j.guard(
        "the tab runs a new shell, not a notice that the old one ended",
        fresh && tab(&dump, 4)["error"].is_null(),
        json!({ "fresh": fresh, "error": tab(&dump, 4)["error"] }),
    );

    j.step("a running program's tab takes a paste and keys pressed before it attaches, in the program's modes");
    let run = |command: String, ready: &str| {
        io.handle().block_on(async {
            let (terminal, stream, mut events) = client
                .spawn_shell_terminal_stream(command, 120, 40)
                .await
                .expect("spawn the program");
            let mut seen = Vec::new();
            while !String::from_utf8_lossy(&seen).contains(ready) {
                match tokio::time::timeout(SETTLE, events.recv_raw()).await {
                    Ok(Some(RawTerminalEvent::Output { data, frame, .. })) => {
                        seen.extend(data);
                        if let Some(seq) = frame {
                            let _ = client.terminal_frame_ack(stream, seq).await;
                        }
                    }
                    Ok(Some(_)) => {}
                    _ => panic!("the program never printed {ready:?}"),
                }
            }
            let _ = client.cancel_stream(stream).await;
            terminal
        })
    };
    let probe = sandbox.root.join("early.sh");
    std::fs::write(
        &probe,
        READ_KEYS.to_string()
            + r#"stty raw -echo
printf '\033[?2004h\033[?1hEARLY_READY\r\n'
printf 'EARLY %s\r\n' "$(read_keys)"
exec sleep 600
"#,
    )
    .expect("write the early probe");
    let program = run(format!("sh '{}'", probe.display()), "EARLY_READY");
    proxy.hold(true);
    open(
        &mut cx,
        &desktop,
        &workstream,
        Kind::Attach { terminal: program },
    );
    let (waiting, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        tab(d, 5)["attaches"] == json!(0) && !tab(d, 5)["fit"].is_null()
    });
    cx.write_to_clipboard(ClipboardItem::new_string("one\ntwo".into()));
    for k in ["a", paste, "up", "ctrl-w", "b"] {
        key(&mut cx, any, k);
    }
    proxy.hold(false);
    let (read, dump) = wait(&mut cx, &desktop, SETTLE, |d| shows(tab(d, 5), "EARLY 6"));
    let early = lines(tab(&dump, 5), "painted")
        .iter()
        .find_map(|l| l.trim().strip_prefix("EARLY ").map(str::to_string))
        .unwrap_or_default();
    j.guard(
        "the program reads them once and in order: the paste bracketed, the arrow in application mode",
        waiting
            && read
            && early == ["61", "1b5b3230307e", "6f6e650d74776f", "1b5b3230317e", "1b4f41", "17", "62"].concat(),
        json!({ "waiting": waiting, "early": early }),
    );
    chord(&mut cx, any, "tab.close");

    j.step("keys pressed before an attach that fails go nowhere, and the tab types again once it attaches");
    let program = run("exec cat".into(), "");
    proxy.hold(true);
    open(
        &mut cx,
        &desktop,
        &workstream,
        Kind::Attach { terminal: program },
    );
    let (waiting, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        tab(d, 5)["attaches"] == json!(0) && !tab(d, 5)["fit"].is_null()
    });
    for k in ["l", "o", "s", "t", "enter"] {
        key(&mut cx, any, k);
    }
    proxy.cut();
    let (failed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["connection"]["state"] == json!("lost") && !tab(d, 5)["error"].is_null()
    });
    proxy.hold(false);
    let (attached, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        let t = tab(d, 5);
        t["attaches"] == json!(1) && t["frames"].as_u64().unwrap_or(0) > 0
    });
    for k in ["k", "e", "p", "t", "enter"] {
        key(&mut cx, any, k);
    }
    let written = |d: &Value| -> Vec<String> {
        (lines(tab(d, 5), "painted").iter())
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    };
    let echo_and_output = ["kept", "kept"];
    let (_, dump) = wait(&mut cx, &desktop, SETTLE, |d| written(d) == echo_and_output);
    let written = written(&dump);
    j.guard(
        "the program reads only what was typed after the attach that worked",
        waiting && failed && attached && written == echo_and_output,
        json!({ "waiting": waiting, "failed": failed, "attached": attached, "written": written }),
    );
    chord(&mut cx, any, "tab.close");

    j.step("terminal.open shows the dock on its first shell, which takes keys pressed before and after it attaches");
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                setup: "printf 'G5_SETUP_DONE\\n'".into(),
                run: "printf 'G5_DOCK_RUN http://localhost:43210\\n'; exec sleep 600".into(),
                archive: String::new(),
                check: None,
            },
        ))
        .expect("set_scripts");
    // Tall enough that a full-height dock (760) shows whole.
    cx.simulate_window_resize(any, size(px(1400.0), px(1000.0)));
    let (_, before) = wait(&mut cx, &desktop, Duration::ZERO, |_| true);
    let hidden = !painted(&before, "scripts-dock") && painted(&before, "scripts-button");
    proxy.hold(true);
    chord(&mut cx, any, "terminal.open");
    let (opening, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        painted(d, "scripts-dock") && !dock(d)["view"]["fit"].is_null()
    });
    let opening = opening && dock(&dump)["view"]["terminalId"].is_null();
    cx.write_to_clipboard(ClipboardItem::new_string("echo G5_$((40 + 2))".into()));
    for k in [
        "z", "z", "ctrl-u", paste, "_", "e", "a", "r", "l", "y", "enter",
    ] {
        key(&mut cx, any, k);
    }
    proxy.hold(false);
    let (shown, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        painted(d, "scripts-dock")
            && dock(d)["tab"] == json!({ "terminal": 1 })
            && dock(d)["view"]["frames"].as_u64().unwrap_or(0) > 0
    });
    let (early, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        lines(&dock(d)["view"], "painted")
            .iter()
            .any(|l| l.trim() == "G5_42_early")
    });
    j.guard(
        "a paste, text and Ctrl+U pressed before the dock's shell opened all reach it, in order",
        opening && early,
        json!({ "opening": opening, "early": early }),
    );
    for k in [
        "e", "c", "h", "o", "space", "shift-d", "o", "c", "k", "e", "d", "enter",
    ] {
        key(&mut cx, any, k);
    }
    let (typed, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        lines(&dock(d)["view"], "painted")
            .iter()
            .any(|l| l.trim() == "Docked")
    });
    j.guard(
        "the dock opens on terminal 1, and its shell takes the keys",
        hidden && shown && typed,
        json!({ "hidden_before": hidden, "shown": shown, "typed": typed }),
    );
    let body = bounds(&mut cx, "scripts-dock:body").expect("the dock's body is painted");
    let pad = padded(&mut cx, body, &dock(&dump)["view"]);
    j.guard(
        "the dock's shell sits centred inside the same 8px inset",
        holds(&pad) && pad["uneven_rows"] == json!(true),
        pad,
    );
    let shell = dock(&dump)["view"]["terminalId"].clone();

    j.step(
        "terminal.open hides it from inside its shell; chords still land; it reopens on that shell",
    );
    chord(&mut cx, any, "terminal.open");
    let (gone, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        !painted(d, "scripts-dock") && dock(d)["shown"] == json!("closed")
    });
    chord(&mut cx, any, "view.toggleProjectSidebar");
    let (landed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["sidebarCollapsed"] == json!(true)
    });
    chord(&mut cx, any, "view.toggleProjectSidebar");
    chord(&mut cx, any, "terminal.open");
    let (back, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        painted(d, "scripts-dock") && !shell.is_null() && dock(d)["view"]["terminalId"] == shell
    });
    let pressed = click(&mut cx, any, "scripts-button");
    let (off, _) = wait(&mut cx, &desktop, SETTLE, |d| !painted(d, "scripts-dock"));
    let pressed = pressed && click(&mut cx, any, "scripts-button");
    let (on, _) = wait(&mut cx, &desktop, SETTLE, |d| painted(d, "scripts-dock"));
    j.guard(
        "the chord and the status bar button toggle it, and a hidden shell keeps no focus",
        gone && landed && back && pressed && off && on,
        json!({ "hidden": gone, "chord_landed": landed, "same_shell": back, "button": pressed && off && on }),
    );

    j.step(
        "scripts.run opens the dock on Run and starts it; the bar, the tab and the port show it",
    );
    // WHY: off macOS the focused shell takes ctrl+r (reverse search), so Run/Stop stands in.
    let run_or_stop = |cx: &mut TestAppContext| {
        if cfg!(target_os = "macos") {
            chord(cx, any, "scripts.run");
        } else {
            click(cx, any, "scripts-dock:run");
        }
    };
    run_or_stop(&mut cx);
    let (started, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["tab"] == json!("run")
            && dock(d)["body"] == json!("script")
            && shows(&dock(d)["view"], "G5_DOCK_RUN")
            && dock(d)["running"] == json!(true)
            && scripts(d)["running"] == json!(true)
            && painted(d, "scripts-button:running")
            && painted(d, "scripts-dock:tab:run:running")
            && painted(d, "scripts-dock:open-port")
    });
    let opened = click(&mut cx, any, "scripts-dock:open-port");
    let url = cx
        .read(hyprlayer_desktop::effects::dump)
        .as_array()
        .and_then(|e| {
            e.iter()
                .rev()
                .find(|e| e["op"] == json!("openUrl"))
                .cloned()
        })
        .and_then(|e| e["url"].as_str().map(str::to_string));
    j.guard(
        "the Run script paints in the dock, marked running in the bar and on its tab",
        started,
        json!({ "started": started }),
    );
    j.guard(
        "Open :port opens the port the script printed",
        opened && url.as_deref() == Some("http://localhost:43210"),
        json!({ "url": url }),
    );

    j.step("scripts.run again stops it, and the dots go");
    run_or_stop(&mut cx);
    let (stopped, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["running"] == json!(false)
            && scripts(d)["running"] == json!(false)
            && !dock(d)["view"]["exited"].is_null()
            && !painted(d, "scripts-button:running")
    });
    j.guard(
        "the Run exits in place and nothing reads as running",
        stopped,
        json!({ "stopped": stopped }),
    );

    j.step("Run's Configure opens the project's settings dialog; Escape closes it");
    let opened_menu = click(&mut cx, any, "scripts-dock:options");
    let (menu, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        painted(d, "scripts-dock:configure")
    });
    let configured = click(&mut cx, any, "scripts-dock:configure");
    let (dialog, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["projectSettings"]["path"] == json!(project)
            && painted(d, "psettings-scripts")
            && painted(d, "psettings-script:check")
            && painted(d, "psettings-nav:merge")
            && !painted(d, "scripts-dock:menu")
    });
    let opened_merge = click(&mut cx, any, "psettings-nav:merge");
    let (merge_tab, _) = wait(&mut cx, &desktop, SETTLE, |d| painted(d, "psettings-merge"));
    key(&mut cx, any, "escape");
    let (dismissed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        d["shell"]["projectSettings"].is_null()
    });
    j.guard(
        "Configure closes the menu and opens this project's settings, Scripts shown",
        opened_menu && menu && configured && dialog && opened_merge && merge_tab && dismissed,
        json!({ "menu": opened_menu && menu, "dialog": configured && dialog, "merge": opened_merge && merge_tab, "closed": dismissed }),
    );

    j.step("Setup runs from its tab, then shows its status and output, which Clear empties");
    let picked = click(&mut cx, any, "scripts-dock:tab:setup");
    let (setup, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["tab"] == json!("setup") && dock(d)["body"] == json!("setup")
    });
    let ran = click(&mut cx, any, "scripts-dock:run");
    let (passed, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["body"] == json!("setup")
            && dock(d)["status"] == json!("passed")
            && shows(&dock(d)["view"], "G5_SETUP_DONE")
    });
    let cleared = click(&mut cx, any, "scripts-dock:clear");
    let (empty, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["body"] == json!("setup") && dock(d)["view"].is_null()
    });
    j.guard(
        "Run setup runs it live, then the tab shows it passed with its output; Clear empties it",
        picked && setup && ran && passed && cleared && empty,
        json!({ "setup_tab": picked && setup, "passed": ran && passed, "cleared": cleared && empty }),
    );

    j.step(
        "a new shell opens selected; closing it selects Run, which shows the stopped run's output",
    );
    let added = click(&mut cx, any, "scripts-dock:new-terminal");
    let (second, dump) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["tab"] == json!({ "terminal": 2 })
            && dock(d)["shells"] == json!([1, 2])
            && dock(d)["view"]["frames"].as_u64().unwrap_or(0) > 0
    });
    let second_id = text(&dock(&dump)["view"], "/terminalId");
    let closed = click(&mut cx, any, "scripts-dock:tab:terminal:2:close");
    let (selected_run, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["tab"] == json!("run")
            && dock(d)["shells"] == json!([1])
            && dock(d)["body"] == json!("output")
            && shows(&dock(d)["view"], "G5_DOCK_RUN")
    });
    let attachable = io
        .handle()
        .block_on(client.terminal_attach_stream(second_id, None))
        .expect("terminal_attach_stream")
        .is_some();
    j.guard(
        "the closed shell's PTY ends, and Run shows the output the stopped run left",
        added && second && closed && selected_run && !attachable,
        json!({ "opened": added && second, "selected_run": closed && selected_run, "attachable": attachable }),
    );

    j.step("on the right it is a 420 wide column; it folds to its header and maximizes to 760");
    // The right dock sits at the changes aside's foot, so it shows only with the aside.
    let changes_hidden = |cx: &mut TestAppContext, hidden: bool| {
        cx.update(|cx| {
            nav.update(cx, |n, cx| {
                n.state.changes_hidden = hidden;
                cx.notify();
            })
        })
    };
    // With the aside hidden, the dock's chord opens the aside rather than closing the dock.
    let moved = click(&mut cx, any, "scripts-dock:position");
    chord(&mut cx, any, "terminal.open");
    let (right, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        scripts(d)["position"] == json!("right")
            && dock(d)["shown"] == json!("open")
            && painted(d, "scripts-aside")
    });
    let (column, header) = (
        size_of(&mut cx, "scripts-aside"),
        size_of(&mut cx, "scripts-dock:header"),
    );
    let folded = click(&mut cx, any, "scripts-dock:minimize");
    let (fold, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["fold"] == json!("collapsed") && !painted(d, "scripts-dock:body")
    });
    let folded_size = size_of(&mut cx, "scripts-dock");
    chord(&mut cx, any, "terminal.toggleFullscreen");
    let (maximized, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        scripts(d)["maximized"] == json!(true)
            && dock(d)["fold"] == json!("expanded")
            && painted(d, "scripts-dock:body")
    });
    let max_size = size_of(&mut cx, "scripts-dock");
    j.guard(
        "the column is 420 wide with a 36 tall header; folded it is the header; maximized 760",
        moved
            && right
            && column[0] == json!(420.0)
            && header[1] == json!(36.0)
            && folded
            && fold
            && folded_size[1] == json!(37.0)
            && maximized
            && max_size[1] == json!(760.0),
        json!({ "width": column[0], "header": header[1], "folded": folded_size[1], "maximized": max_size[1] }),
    );

    j.step("at the bottom its edge resizes it between 140 and 760, and the size persists");
    let moved = click(&mut cx, any, "scripts-dock:position");
    changes_hidden(&mut cx, true);
    chord(&mut cx, any, "terminal.toggleFullscreen");
    let (bottom, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        scripts(d)["position"] == json!("bottom") && scripts(d)["maximized"] == json!(false)
    });
    let (default, header) = (
        size_of(&mut cx, "scripts-dock"),
        size_of(&mut cx, "scripts-dock:header"),
    );
    drag_y(&mut cx, any, "scripts-dock:resize", -60.0);
    let taller = size_of(&mut cx, "scripts-dock");
    drag_y(&mut cx, any, "scripts-dock:resize", 1000.0);
    let shortest = size_of(&mut cx, "scripts-dock");
    let state = desktop_dir.join("config").join("native-client-state.json");
    let (saved, _) = wait(&mut cx, &desktop, SETTLE, |_| {
        std::fs::read_to_string(&state)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .is_some_and(|file| {
                file["hosts"].as_object().is_some_and(|hosts| {
                    hosts.values().any(|h| {
                        h["scripts"]["height"] == json!(140.0)
                            && h["scripts"]["position"] == json!("bottom")
                    })
                })
            })
    });
    j.guard(
        "320 tall with a 42 tall header by default; the edge takes it to 380 and floors it at 140, saved",
        moved
            && bottom
            && default[1] == json!(320.0)
            && header[1] == json!(42.0)
            && taller[1] == json!(380.0)
            && shortest[1] == json!(140.0)
            && saved,
        json!({ "default": default[1], "header": header[1], "dragged_up": taller[1], "floor": shortest[1], "saved": saved }),
    );

    j.step("full height on a dock that already shows leaves focus where it was");
    let picked = click(&mut cx, any, "scripts-dock:tab:terminal:1");
    let (shell_shown, _) = wait(&mut cx, &desktop, SETTLE, |d| {
        dock(d)["body"] == json!("terminal") && dock(d)["view"]["frames"].as_u64().unwrap_or(0) > 0
    });
    cx.update_window(any, |_, window, cx| {
        let focus = nav.read(cx).focus_handle(cx);
        window.focus(&focus, cx)
    })
    .expect("the window");
    chord(&mut cx, any, "terminal.toggleFullscreen");
    chord(&mut cx, any, "terminal.toggleFullscreen");
    for k in [
        "e", "c", "h", "o", "space", "shift-m", "a", "x", "e", "d", "enter",
    ] {
        key(&mut cx, any, k);
    }
    let (_, dump) = wait(&mut cx, &desktop, Duration::from_secs(2), |_| false);
    let stayed = !shows(&dock(&dump)["view"], "Maxed");
    j.guard(
        "the chord neither moves focus into the dock's shell nor types into it",
        picked && shell_shown && stayed,
        json!({ "shell_shown": picked && shell_shown, "focus_stayed": stayed }),
    );

    cx.update(|cx| cx.quit());
    drop(server);
    j.finish();
}
