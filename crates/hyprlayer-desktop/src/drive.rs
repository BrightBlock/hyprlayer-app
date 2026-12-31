//! The debug-only drive bridge: newline JSON over a Unix socket or a named pipe so a script can
//! find, click, right-click and key tracked elements, type into, paste into and drop files on the
//! composer, read the state dump, capture the window and post a notification. Each line is
//! `{"op": …}`; each answer is one line with `"ok"`. Ops are listed in `answer`. Release builds
//! have it only with the `drive-bridge` feature.

use std::pin::Pin;
use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, ClipboardEntry, ClipboardItem, Entity, ExternalPaths, FileDropEvent,
    Global, Image, ImageFormat, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, OperatingSystem, PlatformInput, Window,
};
use hyprlayer_ui::theme::Tokens;
use hyprlayer_ui::track::{Aim, Tracker};
use hyprlayer_ui::type_scale::{Type, Typed as _};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use hyprlayer_client::geometry::{MIN_H, MIN_W};

use crate::config::Config;
use crate::desktop::Desktop;
use crate::endpoint;
use crate::features::terminal::{self, Kind};
use crate::io::Io;
use crate::navigation::Navigation;

/// Holds the endpoint's path, for a script that knows only the profile.
pub const POINTER: &str = "native-drive-socket";

type Later = Pin<Box<dyn Future<Output = Value> + Send>>;

enum Answer {
    Now(Value),
    /// Runs on the io thread: a subprocess or a blocking call.
    Later(Later),
}

type Ask = (Value, oneshot::Sender<Answer>);

#[derive(Default)]
struct DriveClipboard(Option<ClipboardItem>);

impl Global for DriveClipboard {}

pub fn serve(
    config: &Config,
    window: AnyWindowHandle,
    desktop: Entity<Desktop>,
    io: &Io,
    cx: &mut App,
) {
    let data = &config.paths.data;
    let path = endpoint::path(data, endpoint::DRIVE);
    let bound = {
        let _runtime = io.handle().enter();
        endpoint::Listener::bind(&path)
    };
    let mut listener = match bound {
        Ok(listener) => listener,
        Err(e) => {
            log::error!("the drive bridge cannot listen on {}: {e}", path.display());
            return;
        }
    };
    let _ = std::fs::write(data.join(POINTER), path.display().to_string());
    log::info!("drive bridge listening on {}", path.display());
    let (tx, mut rx) = unbounded_channel::<Ask>();
    io.handle().spawn(async move {
        while let Ok(stream) = listener.accept().await {
            tokio::spawn(converse(stream, tx.clone()));
        }
    });
    let identifier = config.identifier.clone();
    cx.spawn(async move |cx| {
        while let Some((request, reply)) = rx.recv().await {
            let answer = cx.update(|cx| answer(&request, window, &desktop, &identifier, cx));
            let _ = reply.send(answer);
        }
    })
    .detach();
}

async fn converse(stream: endpoint::Stream, asks: UnboundedSender<Ask>) {
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(request) => {
                let (tx, rx) = oneshot::channel();
                if asks.send((request, tx)).is_err() {
                    return;
                }
                match rx.await {
                    Ok(Answer::Now(value)) => value,
                    Ok(Answer::Later(later)) => later.await,
                    Err(_) => failed("the app is shutting down"),
                }
            }
            Err(e) => failed(&format!("not JSON: {e}")),
        };
        if write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .is_err()
        {
            return;
        }
    }
}

fn failed(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

fn text<'a>(request: &'a Value, key: &str) -> Option<&'a str> {
    request.get(key).and_then(Value::as_str)
}

fn answer(
    request: &Value,
    window: AnyWindowHandle,
    desktop: &Entity<Desktop>,
    identifier: &str,
    cx: &mut App,
) -> Answer {
    let op = text(request, "op").unwrap_or_default();
    let id = text(request, "id").unwrap_or_default();
    // A read paints first: a covered macOS window, or a Hyprland one behind a lock screen that
    // still reports visible, draws no frame on its own.
    if matches!(
        op,
        "ids" | "find" | "click" | "right_click" | "hover" | "drop" | "state"
    ) {
        let _ = window.update(cx, |_, window, cx| frame(window, cx));
    }
    Answer::Now(match op {
        "ids" => {
            let ids: Vec<Value> = Tracker::ids(cx)
                .into_iter()
                .map(|(id, b)| json!({ "id": id, "bounds": bounds(b) }))
                .collect();
            json!({ "ok": true, "ids": ids })
        }
        "fonts" => fonts(cx),
        "specimen" => {
            let on = request.get("on").and_then(Value::as_bool).unwrap_or(true);
            desktop.update(cx, |d, cx| {
                d.specimen = on;
                cx.notify();
            });
            json!({ "ok": true, "on": on, "rows": specimen_rows() })
        }
        "os-appearance" => {
            let mode = match text(request, "mode") {
                Some("dark") => Some(hyprlayer_ui::theme::Mode::Dark),
                Some("light") => Some(hyprlayer_ui::theme::Mode::Light),
                _ => None,
            };
            match mode {
                Some(mode) => {
                    desktop.update(cx, |d, cx| d.set_os_appearance(mode, cx));
                    json!({ "ok": true, "mode": text(request, "mode") })
                }
                None => failed("os-appearance needs mode: dark|light"),
            }
        }
        "reduce-motion" => {
            let on = request.get("on").and_then(Value::as_bool).unwrap_or(true);
            cx.set_reduce_motion(on);
            json!({ "ok": true, "on": cx.reduce_motion() })
        }
        "find" => match Tracker::find(cx, id) {
            Some(b) => json!({ "ok": true, "id": id, "bounds": bounds(b) }),
            None => failed(&format!("{id} is not painted")),
        },
        "click" | "right_click" => {
            let button = match op {
                "click" => MouseButton::Left,
                _ => MouseButton::Right,
            };
            match window
                .update(cx, |_, window, cx| press_id(window, id, button, cx))
                .ok()
                .flatten()
            {
                Some(Aim::Open(at)) => json!({ "ok": true, "id": id, "at": xy(at) }),
                Some(Aim::Covered { at, by }) => json!({
                    "ok": false,
                    "id": id,
                    "at": xy(at),
                    "coveredBy": by,
                    "error": covered(id, &by),
                }),
                None => failed(&format!("{id} is not painted")),
            }
        }
        "hover" => match Tracker::find(cx, id) {
            Some(b) => {
                let at = b.center();
                let moved = window
                    .update(cx, |_, window, cx| hover(window, at, cx))
                    .is_ok();
                json!({ "ok": moved, "id": id, "at": [f32::from(at.x), f32::from(at.y)] })
            }
            None => failed(&format!("{id} is not painted")),
        },
        // What a Finder or Explorer drop does: `paths` dropped on the tracked element `id`.
        "drop" => {
            let paths: Vec<std::path::PathBuf> = request
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(Into::into).collect())
                .unwrap_or_default();
            match (Tracker::find(cx, id), paths.is_empty()) {
                (_, true) => failed("needs paths: [..]"),
                (None, _) => failed(&format!("{id} is not painted")),
                (Some(b), _) => {
                    let at = b.center();
                    let dropped = window
                        .update(cx, |_, window, cx| drop_paths(window, at, paths, cx))
                        .is_ok();
                    json!({ "ok": dropped, "id": id, "at": [f32::from(at.x), f32::from(at.y)] })
                }
            }
        }
        "key" => {
            let keystroke = text(request, "keystroke").unwrap_or_default().to_string();
            if text(request, "mode") == Some("compositor") {
                let focus = request
                    .get("focus")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                return Answer::Later(Box::pin(compositor_key(keystroke, focus)));
            }
            let os = if cfg!(target_os = "macos") {
                OperatingSystem::Mac
            } else if cfg!(windows) {
                OperatingSystem::Windows
            } else {
                OperatingSystem::Linux
            };
            match Keystroke::parse_with_os(&keystroke, os) {
                Ok(key) => {
                    let handled = window
                        .update(cx, |_, window, cx| window.dispatch_keystroke(key, cx))
                        .unwrap_or(false);
                    hyprlayer_ui::keys::forget(cx);
                    json!({ "ok": true, "keystroke": keystroke, "handled": handled })
                }
                Err(e) => failed(&format!("{keystroke}: {e}")),
            }
        }
        // The path the next file picker answers with, so a live check gets past it.
        "pick" => match text(request, "path") {
            Some(path) => {
                crate::features::prompts::answer_next_pick(path.into(), cx);
                json!({ "ok": true, "path": path })
            }
            None => failed("pick needs a path"),
        },
        "state" => {
            let mut state = desktop.read(cx).dump(cx);
            state["visible"] = json!(window.update(cx, |_, w, _| w.is_visible()).unwrap_or(false));
            if let Ok(b) = window.update(cx, |_, w, _| w.bounds()) {
                state["bounds"] = bounds(b);
            }
            state["ok"] = json!(true);
            state
        }
        "capture" => {
            let Some(path) = text(request, "path").map(str::to_string) else {
                return Answer::Now(failed("capture needs a path"));
            };
            if request.get("render").and_then(Value::as_bool) == Some(true) {
                return render(path, window, cx);
            }
            return Answer::Later(capture(path, window, cx));
        }
        "notify" => {
            let title = text(request, "title").unwrap_or("Hyprlayer").to_string();
            let body = text(request, "body").unwrap_or_default().to_string();
            let identifier = identifier.to_string();
            return Answer::Later(Box::pin(async move {
                let sent = tokio::task::spawn_blocking(move || {
                    crate::notify::send(&identifier, &title, &body, None)
                })
                .await;
                match sent {
                    Ok(Ok(())) => json!({ "ok": true }),
                    Ok(Err(e)) => failed(&e.to_string()),
                    Err(e) => failed(&e.to_string()),
                }
            }));
        }
        "terminal-open" => {
            let navigation = desktop.read(cx).navigation.clone();
            let opened =
                terminal_kind(request, &navigation, cx).is_some_and(|(workstream, kind)| {
                    navigation.update(cx, |nav, cx| nav.open_terminal(&workstream, kind, cx))
                });
            if !opened {
                return Answer::Now(failed(
                    "terminal-open needs a kind, and a workstream that is shown or named",
                ));
            }
            json!({ "ok": true })
        }
        "project-settings" => {
            let path = text(request, "path").unwrap_or_default().to_string();
            let navigation = desktop.read(cx).navigation.clone();
            let opened = window
                .update(cx, |_, window, cx| {
                    navigation.update(cx, |n, cx| n.project_settings(&path, window, cx))
                })
                .is_ok();
            json!({ "ok": opened && !path.is_empty() })
        }
        // A PTY running `command`, for a check with no workstream; attach it with terminal-open.
        "terminal-spawn" => {
            let command = text(request, "command").unwrap_or_default().to_string();
            let Some(client) = desktop.read(cx).connection.read(cx).client() else {
                return Answer::Now(failed("not connected"));
            };
            return Answer::Later(Box::pin(async move {
                match client.spawn_shell_terminal_stream(command, 100, 30).await {
                    Ok((terminal, stream, _events)) => {
                        let _ = client.cancel_stream(stream).await;
                        json!({ "ok": true, "terminal": terminal })
                    }
                    Err(e) => failed(&e.message),
                }
            }));
        }
        // Bytes straight to the active tab's PTY, for checks that aren't about the key path.
        "terminal-type" => {
            let text = text(request, "text").unwrap_or_default().to_string();
            let active = terminal::active(desktop.read(cx).navigation.read(cx));
            match active {
                Some(view) => {
                    view.update(cx, |v, cx| v.type_text(&text, cx));
                    json!({ "ok": true })
                }
                None => failed("no terminal tab is open"),
            }
        }
        "drag" | "scroll" => {
            let at = |key: &str| {
                let p = request.get(key)?;
                Some(gpui::point(
                    gpui::px(p.get("x")?.as_f64()? as f32),
                    gpui::px(p.get("y")?.as_f64()? as f32),
                ))
            };
            let modifiers = Modifiers {
                shift: request
                    .get("shift")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                ..Modifiers::default()
            };
            let Some(from) = at("from") else {
                return Answer::Now(failed("needs from: {x, y}"));
            };
            let lines = request.get("lines").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let to = at("to").unwrap_or(from);
            let done = window
                .update(cx, |_, window, cx| {
                    if op == "scroll" {
                        window.dispatch_event(
                            PlatformInput::Scroll(gpui::ScrollEvent {
                                position: from,
                                delta: gpui::ScrollDelta::Lines(gpui::point(0.0, lines)),
                                modifiers,
                                ..Default::default()
                            }),
                            cx,
                        );
                    } else {
                        drag(window, from, to, modifiers, cx);
                    }
                })
                .is_ok();
            json!({ "ok": done })
        }
        // The focused pane's doc or file tab.
        "type" if text(request, "target") == Some("editor") => {
            let text = text(request, "text").unwrap_or_default().to_string();
            let nav = desktop.read(cx).navigation.clone();
            let editor = nav
                .read(cx)
                .active_view()
                .and_then(|v| crate::features::library::text_editor(&v, cx));
            match editor {
                Some(editor) => {
                    let typed = window
                        .update(cx, |_, window, cx| {
                            editor.update(cx, |e, cx| e.type_text(&text, window, cx))
                        })
                        .is_ok();
                    json!({ "ok": typed })
                }
                None => failed("no doc or file tab is active"),
            }
        }
        "type" => {
            let text = text(request, "text").unwrap_or_default().to_string();
            match composer(desktop, cx) {
                Some(composer) => {
                    let typed = window
                        .update(cx, |_, window, cx| {
                            composer.update(cx, |c, cx| c.type_text(&text, window, cx))
                        })
                        .is_ok();
                    json!({ "ok": typed })
                }
                None => failed("no session is open"),
            }
        }
        // What cmd/ctrl-V does in the composer: images and files attach, text is typed.
        "paste" => {
            let Some(composer) = composer(desktop, cx) else {
                return Answer::Now(failed("no session is open"));
            };
            let Some(item) = cx.default_global::<DriveClipboard>().0.clone() else {
                return Answer::Now(failed("the drive clipboard is empty"));
            };
            let attached = composer.update(cx, |c, cx| c.paste(&item, cx));
            if !attached && let Some(text) = item.text() {
                let _ = window.update(cx, |_, window, cx| {
                    composer.update(cx, |c, cx| c.type_text(&text, window, cx))
                });
            }
            json!({ "ok": true, "attached": attached })
        }
        "clipboard" => {
            let clipboard = cx.default_global::<DriveClipboard>();
            if let Some(path) = text(request, "image") {
                let format = match path
                    .rsplit('.')
                    .next()
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("jpg" | "jpeg") => ImageFormat::Jpeg,
                    Some("tif" | "tiff") => ImageFormat::Tiff,
                    Some("gif") => ImageFormat::Gif,
                    Some("bmp") => ImageFormat::Bmp,
                    Some("webp") => ImageFormat::Webp,
                    _ => ImageFormat::Png,
                };
                match std::fs::read(path) {
                    Ok(bytes) => {
                        clipboard.0 =
                            Some(ClipboardItem::new_image(&Image::from_bytes(format, bytes)))
                    }
                    Err(e) => return Answer::Now(failed(&format!("{path}: {e}"))),
                }
            } else if let Some(set) = text(request, "text") {
                clipboard.0 = Some(ClipboardItem::new_string(set.to_string()));
            }
            let item = clipboard.0.as_ref();
            let images = item.map_or(0, |i| {
                i.entries()
                    .iter()
                    .filter(|e| matches!(e, ClipboardEntry::Image(_)))
                    .count()
            });
            json!({ "ok": true, "text": item.and_then(ClipboardItem::text), "images": images })
        }
        "resize" => {
            let n = |key: &str| {
                request
                    .get(key)
                    .and_then(Value::as_f64)
                    .map(|v| gpui::px(v as f32))
            };
            let (Some(w), Some(h)) = (n("width"), n("height")) else {
                return Answer::Now(failed("resize needs width and height"));
            };
            // `window.resize` skips the window's minimum and sizes the outer surface, shadow included.
            let (w, h) = (w.max(gpui::px(MIN_W as f32)), h.max(gpui::px(MIN_H as f32)));
            let done = window
                .update(cx, |_, window, _| {
                    let sides = gpui_component::window_paddings(window);
                    window.resize(gpui::size(
                        w + sides.left + sides.right,
                        h + sides.top + sides.bottom,
                    ))
                })
                .is_ok();
            json!({ "ok": done, "width": f32::from(w), "height": f32::from(h) })
        }
        // The recorder's failure paths, for a live check of a failure toast or note.
        "fail" if request.get("send").is_some() => {
            let code = match request.get("send").and_then(Value::as_str) {
                Some("stale_transcript") => Some("stale_transcript"),
                Some("session_not_found") => Some("session_not_found"),
                _ => None,
            };
            let Some(code) = code else {
                return Answer::Now(failed(
                    "fail send takes stale_transcript or session_not_found",
                ));
            };
            let queued = crate::features::session::model::FAIL_SENDS
                .lock()
                .map(|mut codes| codes.push(code))
                .is_ok();
            json!({ "ok": queued, "send": code })
        }
        // A validate session's start, for a check of the toast a refused one shows.
        "fail" if request.get("validateStart").is_some() => {
            let n = request
                .get("validateStart")
                .and_then(Value::as_u64)
                .unwrap_or(1) as usize;
            crate::features::review::flow::FAIL_VALIDATE_STARTS
                .store(n, std::sync::atomic::Ordering::SeqCst);
            json!({ "ok": true, "validateStart": n })
        }
        // An action agent's launch, for a check of the toast a failed one shows.
        "fail" if request.get("actionLaunch").is_some() => {
            let n = request
                .get("actionLaunch")
                .and_then(Value::as_u64)
                .unwrap_or(1) as usize;
            crate::features::terminal::FAIL_ACTION_LAUNCHES
                .store(n, std::sync::atomic::Ordering::SeqCst);
            json!({ "ok": true, "actionLaunch": n })
        }
        // A doc save's read-back, for a check of what a failed one leaves behind.
        "fail" if request.get("savedReads").is_some() => {
            let n = request
                .get("savedReads")
                .and_then(Value::as_u64)
                .unwrap_or(1) as usize;
            crate::features::library::FAIL_SAVED_READS
                .store(n, std::sync::atomic::Ordering::SeqCst);
            json!({ "ok": true, "savedReads": n })
        }
        "fail" if request.get("agentSettingsSaves").is_some() => {
            let n = request
                .get("agentSettingsSaves")
                .and_then(Value::as_u64)
                .unwrap_or(1) as usize;
            let delay_ms = request.get("delayMs").and_then(Value::as_u64).unwrap_or(0);
            crate::features::agents::FAIL_AGENT_SETTINGS_DELAY_MS
                .store(delay_ms, std::sync::atomic::Ordering::SeqCst);
            crate::features::agents::FAIL_AGENT_SETTINGS_SAVES
                .store(n, std::sync::atomic::Ordering::SeqCst);
            json!({ "ok": true, "agentSettingsSaves": n, "delayMs": delay_ms })
        }
        "fail" => {
            let op = request
                .get("effect")
                .cloned()
                .and_then(|v| serde_json::from_value::<crate::effects::Op>(v).ok());
            let Some(op) = op else {
                return Answer::Now(failed(
                    "fail needs an effect: copy, openPath, reveal, notify…",
                ));
            };
            let on = request.get("on").and_then(Value::as_bool).unwrap_or(true);
            crate::effects::fail(op, on, cx);
            json!({ "ok": true, "on": on })
        }
        // Answers first: quitting now would close the socket before the reply is written.
        "quit" => {
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                cx.update(|cx| cx.quit());
            })
            .detach();
            json!({ "ok": true })
        }
        #[cfg(feature = "perf-probe")]
        op if op.starts_with("perf-") => match crate::perf::op(op, request, window, desktop, cx) {
            crate::perf::Reply::Now(value) => value,
            crate::perf::Reply::Later(rx) => {
                return Answer::Later(Box::pin(async move {
                    rx.await
                        .unwrap_or_else(|_| failed("the probe dropped its reply"))
                }));
            }
        },
        other => failed(&format!(
            "unknown op {other:?}; ops: ids, find, click, right_click, hover, drop, key, pick, type, paste, state, capture, notify, terminal-spawn, terminal-open, terminal-type, drag, scroll, resize, clipboard, fonts, specimen, fail, quit"
        )),
    })
}

fn bounds(b: gpui::Bounds<gpui::Pixels>) -> Value {
    json!({
        "x": f32::from(b.origin.x),
        "y": f32::from(b.origin.y),
        "w": f32::from(b.size.width),
        "h": f32::from(b.size.height),
    })
}

/// The bridge's answer to an op that needs no io thread, as the E2E tier asks it.
pub fn ask(
    request: &Value,
    window: AnyWindowHandle,
    desktop: &Entity<Desktop>,
    cx: &mut App,
) -> Value {
    match answer(request, window, desktop, "", cx) {
        Answer::Now(value) => value,
        Answer::Later(_) => failed("this op runs on the io thread"),
    }
}

/// Renders and lays out one frame in place, so `painted` is current on a window that draws
/// nothing on its own; a `resize` would do it too, but the user sees the window jump.
fn frame(window: &mut Window, cx: &mut App) {
    window.refresh();
    window.draw(cx).clear(cx);
}

/// The `hover` op's events, public so the E2E tier moves the pointer the same way.
pub fn hover(window: &mut Window, position: gpui::Point<gpui::Pixels>, cx: &mut App) {
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }),
        cx,
    );
}

// WHY: pressed even when covered, as a real press lands on whatever covers `id`.
pub fn press_id(window: &mut Window, id: &str, button: MouseButton, cx: &mut App) -> Option<Aim> {
    let aim = Tracker::aim(cx, window, id)?;
    press(window, aim.at(), button, cx);
    Some(aim)
}

pub fn covered(id: &str, by: &[gpui::SharedString]) -> String {
    match by.first() {
        Some(top) => format!("{id} is covered by {top}"),
        None => format!("{id} is covered by an untracked element"),
    }
}

fn xy(at: gpui::Point<gpui::Pixels>) -> Value {
    json!([f32::from(at.x), f32::from(at.y)])
}

/// The `click` op's events, public so the E2E tier clicks the same way.
pub fn click(window: &mut Window, position: gpui::Point<gpui::Pixels>, cx: &mut App) {
    press(window, position, MouseButton::Left, cx);
}

/// The `right_click` op's events: what opens a `context_menu`.
pub fn right_click(window: &mut Window, position: gpui::Point<gpui::Pixels>, cx: &mut App) {
    press(window, position, MouseButton::Right, cx);
}

/// The `drop` op's OS file-drop events, public so the E2E tier drops the same way. Each step
/// paints, as the OS's do, so the hit test sees the drop zone.
pub fn drop_paths(
    window: &mut Window,
    position: gpui::Point<gpui::Pixels>,
    paths: Vec<std::path::PathBuf>,
    cx: &mut App,
) {
    let paths = ExternalPaths(paths.into());
    [
        FileDropEvent::Entered { position, paths },
        FileDropEvent::Pending { position },
        FileDropEvent::Submit { position },
    ]
    .into_iter()
    .for_each(|event| {
        frame(window, cx);
        window.dispatch_event(PlatformInput::FileDrop(event), cx);
    });
}

fn press(
    window: &mut Window,
    position: gpui::Point<gpui::Pixels>,
    button: MouseButton,
    cx: &mut App,
) {
    let modifiers = Modifiers::default();
    hover(window, position, cx);
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
}

fn drag(
    window: &mut Window,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
    modifiers: Modifiers,
    cx: &mut App,
) {
    let button = MouseButton::Left;
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position: from,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    // The first move only starts a GPUI drag; `on_drag_move` hears the moves after it.
    let toward =
        |a: gpui::Pixels, b: gpui::Pixels| a + (b - a).min(gpui::px(4.0)).max(gpui::px(-4.0));
    let nudge = gpui::point(toward(from.x, to.x), toward(from.y, to.y));
    for position in [nudge, to] {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(button),
                modifiers,
            }),
            cx,
        );
    }
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position: to,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
}

/// The tab's workstream is the one named, or the one shown.
fn terminal_kind(
    request: &Value,
    navigation: &Entity<Navigation>,
    cx: &App,
) -> Option<(String, Kind)> {
    let workstream = text(request, "workstream")
        .or_else(|| navigation.read(cx).route.item())?
        .to_string();
    let kind = match text(request, "kind")? {
        "attach" => Kind::Attach {
            terminal: text(request, "terminal")?.to_string(),
        },
        "shell" => Kind::Shell {
            workstream: workstream.clone(),
        },
        "agent" => Kind::Agent {
            workstream: workstream.clone(),
            engine: text(request, "engine")
                .unwrap_or(hyprlayer_core::settings::DEFAULT_ENGINE_ID)
                .to_string(),
        },
        "script" => Kind::Script {
            workstream: workstream.clone(),
            kind: hyprlayer_models::ScriptKind::Run,
        },
        _ => return None,
    };
    Some((workstream, kind))
}

async fn run(program: &str, args: &[String]) -> Value {
    let mut command = tokio::process::Command::new(program);
    // CREATE_NO_WINDOW: a console child of a GUI process would open a console over the capture.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    // grim blocks while its output is off (DPMS), so no op waits on a tool forever.
    let output = command.args(args).kill_on_drop(true).output();
    let Ok(output) = tokio::time::timeout(std::time::Duration::from_secs(10), output).await else {
        return failed(&format!("{program} did not finish within 10 s"));
    };
    match output {
        Ok(out) => json!({
            "ok": out.status.success(),
            "status": out.status.code(),
            "stdout": String::from_utf8_lossy(&out.stdout).trim(),
            "stderr": String::from_utf8_lossy(&out.stderr).trim(),
        }),
        Err(e) => failed(&format!("{program}: {e}")),
    }
}

const SPECIMEN: [(Type, Option<f32>, bool, &str); 21] = [
    (Type::Display, None, false, "Your name"),
    (Type::H1, None, false, "Good afternoon, Jt"),
    (Type::H2, None, false, "verify-demo"),
    (Type::H3, None, false, "Ready for review"),
    (Type::Title, None, false, "Projects"),
    (
        Type::BodyLg,
        None,
        false,
        "A plan body sets at body-lg, 0123456789.",
    ),
    (
        Type::Body,
        None,
        false,
        "Fix greeting letter spacing 0123456789",
    ),
    (Type::Body, Some(500.0), false, "New session"),
    (
        Type::Body,
        Some(600.0),
        false,
        "Embed the static fonts in the GPUI client",
    ),
    (Type::Body, Some(700.0), false, "Lost the connection"),
    (
        Type::Ui,
        None,
        false,
        "Search 663 documents, workstreams, agents...",
    ),
    (Type::Ui, None, true, "1,024 tokens 11:11"),
    (
        Type::Ui,
        Some(500.0),
        false,
        "Ready for review: type scale parity",
    ),
    (Type::Ui, Some(600.0), false, "Planning"),
    (Type::UiSm, None, false, "Resume tour 1/9"),
    (Type::UiSm, Some(600.0), false, "Approve & build"),
    (Type::Meta, None, false, "folder · verify-demo · 29s"),
    (Type::Meta, Some(500.0), false, "+12 -3"),
    (Type::Meta, Some(600.0), false, "General"),
    (Type::Label, None, false, "LATEST ACTIVITY"),
    (Type::Tag, None, false, "READY FOR REVIEW"),
];

fn specimen_rows() -> Value {
    SPECIMEN
        .iter()
        .map(|(token, weight, tabular, text)| {
            json!({ "token": format!("{token:?}"), "weight": weight, "tabular": tabular, "text": text })
        })
        .collect()
}

pub fn specimen(t: Tokens) -> gpui::AnyElement {
    use gpui::prelude::FluentBuilder as _;
    use gpui::{IntoElement as _, ParentElement as _, Styled as _};
    gpui::div()
        .size_full()
        .p(gpui::px(24.0))
        .bg(t.surface)
        .text_color(t.ink)
        .children(SPECIMEN.iter().map(|&(token, weight, tabular, text)| {
            gpui::div()
                .whitespace_nowrap()
                .typed(token)
                .when_some(weight, |row, w| row.font_weight(gpui::FontWeight(w)))
                .when(tabular, |row| row.tabular())
                .child(text)
        }))
        .into_any_element()
}

/// Each type token's face as this OS's text system resolved it; a fallback means a missing font.
fn fonts(cx: &App) -> Value {
    let ts = cx.text_system();
    let fallback = ts.resolve_font(&gpui::font("Hyprlayer No Such Family"));
    let tokens: Vec<Value> = Type::ALL
        .iter()
        .map(|&token| {
            let spec = token.spec();
            let id = ts.resolve_font(&gpui::Font {
                weight: spec.weight,
                ..gpui::font(spec.family)
            });
            let upm = gpui::px(ts.units_per_em(id) as f32);
            let advance = ts.advance(id, upm, 'H').map(|s| f32::from(s.width).round());
            json!({
                "token": format!("{token:?}"),
                "family": spec.family,
                "weight": spec.weight.0,
                "size": spec.size,
                "fallback": id == fallback,
                "advance_h": advance.ok(),
            })
        })
        .collect();
    let families: Vec<String> = ts
        .all_font_names()
        .into_iter()
        .filter(|f| f.starts_with("Hyprlayer "))
        .collect();
    json!({ "ok": true, "families": families, "tokens": tokens })
}

/// The scene drawn offscreen at device scale: no native chrome, and no screen needed.
#[cfg(feature = "render-capture")]
fn render(path: String, window: AnyWindowHandle, cx: &mut App) -> Answer {
    let image = window
        .update(cx, |_, window, cx| {
            frame(window, cx);
            window.render_to_image()
        })
        .map_err(|e| e.to_string())
        .and_then(|image| image.map_err(|e| e.to_string()));
    match image {
        Ok(image) => Answer::Later(Box::pin(async move {
            let (width, height) = image.dimensions();
            let saved = tokio::task::spawn_blocking({
                let path = path.clone();
                move || image.save(&path)
            })
            .await;
            match saved {
                Ok(Ok(())) => json!({ "ok": true, "path": path, "width": width, "height": height }),
                Ok(Err(e)) => failed(&e.to_string()),
                Err(e) => failed(&e.to_string()),
            }
        })),
        Err(e) => Answer::Now(failed(&e)),
    }
}

#[cfg(not(feature = "render-capture"))]
fn render(_path: String, _window: AnyWindowHandle, _cx: &mut App) -> Answer {
    Answer::Now(failed(
        "capture with render needs --features render-capture",
    ))
}

#[cfg(target_os = "macos")]
fn capture(path: String, window: AnyWindowHandle, cx: &mut App) -> Later {
    let number = window
        .update(cx, |_, window, _| window_number(window))
        .ok()
        .flatten();
    Box::pin(async move {
        let Some(number) = number else {
            return failed("no AppKit window behind this GPUI window");
        };
        let mut done = run(
            "screencapture",
            &[
                "-x".into(),
                "-o".into(),
                format!("-l{number}"),
                path.clone(),
            ],
        )
        .await;
        done["path"] = json!(path);
        done["window"] = json!(number);
        done
    })
}

/// The CGWindowID `screencapture -l` takes.
#[cfg(target_os = "macos")]
fn window_number(window: &Window) -> Option<isize> {
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // `Window` has an inherent `window_handle` too; this is raw-window-handle's.
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    // SAFETY: GPUI's live content view, read on the main thread that owns it.
    let view = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    Some(view.window()?.windowNumber())
}

/// What the screen shows in the window's frame: a covered window captures its cover, and a
/// display that is off captures its last frame.
#[cfg(windows)]
fn capture(path: String, window: AnyWindowHandle, cx: &mut App) -> Later {
    let hwnd = window
        .update(cx, |_, window, _| hwnd(window))
        .ok()
        .flatten();
    Box::pin(async move {
        let Some(hwnd) = hwnd else {
            return failed("no Win32 window behind this GPUI window");
        };
        let script = CAPTURE_PS
            .replace("{hwnd}", &hwnd.to_string())
            .replace("{path}", &path.replace('\'', "''"));
        let args = ["-NoProfile", "-NonInteractive", "-Command", &script].map(String::from);
        let mut done = run("powershell.exe", &args).await;
        done["path"] = json!(path);
        done["window"] = json!(hwnd);
        done
    })
}

/// DWM's frame bounds are physical pixels, so the script opts into per-monitor DPI first.
#[cfg(windows)]
const CAPTURE_PS: &str = r#"$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type 'using System; using System.Runtime.InteropServices; public static class Hl { public struct R { public int L, T, Rt, B; } [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v); [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out R r, int s); }'
[Hl]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null
$r = New-Object Hl+R
if ([Hl]::DwmGetWindowAttribute([IntPtr]{hwnd}, 9, [ref]$r, 16)) { throw 'no frame bounds' }
$b = New-Object System.Drawing.Bitmap ($r.Rt - $r.L), ($r.B - $r.T)
[System.Drawing.Graphics]::FromImage($b).CopyFromScreen($r.L, $r.T, 0, 0, $b.Size)
$b.Save('{path}', [System.Drawing.Imaging.ImageFormat]::Png)
"$($r.L),$($r.T) $($r.Rt - $r.L)x$($r.B - $r.T)""#;

#[cfg(windows)]
fn hwnd(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    Some(win32.hwnd.get())
}

/// Wayland under Hyprland only: the compositor knows where the window is.
#[cfg(target_os = "linux")]
fn capture(path: String, _window: AnyWindowHandle, _cx: &mut App) -> Later {
    Box::pin(async move {
        let geometry = match hyprland_geometry().await {
            Ok(geometry) => geometry,
            Err(e) => return failed(&e),
        };
        let mut done = run("grim", &["-g".into(), geometry, path.clone()]).await;
        done["path"] = json!(path);
        done
    })
}

#[cfg(target_os = "linux")]
async fn hyprland_geometry() -> Result<String, String> {
    let clients = run("hyprctl", &["clients".into(), "-j".into()]).await;
    if clients["ok"] != json!(true) {
        return Err(format!("hyprctl clients failed: {clients}"));
    }
    let list: Value = serde_json::from_str(clients["stdout"].as_str().unwrap_or_default())
        .map_err(|e| format!("hyprctl clients -j: {e}"))?;
    let pid = std::process::id();
    let client = list
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["pid"].as_u64() == Some(u64::from(pid)))
        .ok_or_else(|| format!("Hyprland lists no window for pid {pid}"))?;
    let n = |v: &Value, i: usize| v[i].as_i64().unwrap_or_default();
    let (at, size) = (&client["at"], &client["size"]);
    Ok(format!(
        "{},{} {}x{}",
        n(at, 0),
        n(at, 1),
        n(size, 0),
        n(size, 1)
    ))
}

/// A key the compositor delivers, with a real input serial, which Wayland requires before it
/// lets a client set the clipboard. Hyprland only; the G1 record proved the Lua form.
async fn compositor_key(keystroke: String, focus: bool) -> Value {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return failed("compositor keys need Hyprland (HYPRLAND_INSTANCE_SIGNATURE is unset)");
    }
    let mut parts: Vec<&str> = keystroke.split('-').collect();
    let key = parts.pop().unwrap_or_default();
    let mods: Vec<&str> = parts
        .into_iter()
        .map(|m| match m {
            "ctrl" => "CTRL",
            "shift" => "SHIFT",
            "alt" => "ALT",
            "cmd" | "super" | "platform" => "SUPER",
            other => other,
        })
        .collect();
    let key = match key {
        "enter" => "Return".to_string(),
        "escape" => "Escape".to_string(),
        "tab" => "Tab".to_string(),
        "space" => "space".to_string(),
        "backspace" => "BackSpace".to_string(),
        k if k.chars().count() == 1 => k.to_uppercase(),
        k => k.to_string(),
    };
    let pid = std::process::id();
    // Opt-in, since it moves the user's focus; the G1 probe focused first and proved one modifier.
    let focused = if focus {
        let dispatch = format!("hl.dsp.focus({{ window = \"pid:{pid}\" }})");
        run("hyprctl", &["dispatch".into(), dispatch]).await
    } else {
        Value::Null
    };
    let lua = format!(
        "hl.dsp.send_shortcut({{ mods = \"{}\", key = \"{key}\", window = \"pid:{pid}\" }})",
        mods.join(" ")
    );
    let mut done = run("hyprctl", &["dispatch".into(), lua.clone()]).await;
    done["dispatched"] = json!(lua);
    done["focus"] = focused;
    done
}

fn composer(
    desktop: &Entity<Desktop>,
    cx: &App,
) -> Option<Entity<crate::features::session::composer::Composer>> {
    desktop.read(cx).session_tab(cx)?.read(cx).composer(cx)
}
