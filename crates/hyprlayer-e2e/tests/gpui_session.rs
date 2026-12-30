//! A chat session in the GPUI client against the real server: the stub agents of
//! `session_lifecycle`, `parallel_permission_asks` and `mid_turn_messages`, and an implement
//! turn for the ready card, opened as tabs from the status bar's session rows and driven through
//! each tab's session model in a `TestAppContext`, attached through a proxy that can cut its
//! link. At each rest the model's items, and the rows its transcript painted, are checked against
//! an independent fold of the whole log read by a second client. Needs `--features gpui`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, AppContext as _, ClipboardItem, Entity, Image, ImageFormat, Keystroke,
    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    TestAppContext, VisualTestContext, point, px,
};
use gpui_component::Root;
use hyprlayer_client::client_identity::NATIVE_CLIENT_ID;
use hyprlayer_client::hosts::Target;
use hyprlayer_client::paths::AppPaths;
use hyprlayer_client::session::replay::{canon, fold_log, snapshot};
use hyprlayer_client::session::transcript::{
    ItemKind, PermissionDecision, SessionView, TranscriptItem,
};
use hyprlayer_core::models::{AgentControlLevel, CutBy};
use hyprlayer_core::models::{LogCursor, SessionLogEntry};
use hyprlayer_core::settings::CustomPrompt;
use hyprlayer_core::{Harness, PermissionMode, SessionEvent, Stage};
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::desktop::Desktop;
use hyprlayer_desktop::drive;
use hyprlayer_desktop::features::session::composer::Composer;
use hyprlayer_desktop::features::session::model::{self, SessionModel};
use hyprlayer_desktop::features::session::rows::{self, Row};
use hyprlayer_desktop::features::session::store;
use hyprlayer_desktop::features::session::tab::SessionTab;
use hyprlayer_desktop::features::session::tools::Naming;
use hyprlayer_desktop::features::session::transcript::harness_label;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::shell;
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, env_var, set_level, tool_text, update_settings,
};
use hyprlayer_e2e::desktop::{draw_requested_frames, landed, panes, settle, sidebar_line};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::plans::{PLAN, shared_thoughts};
use hyprlayer_e2e::proxy::Proxy;
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, claude_stubs, eventually, json, text,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::rpc::WatchedSession;
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);

/// An implement turn that presents an inline plan, edits the worktree from the shell and ends.
const READY_STUB: &str = r##"#!/bin/sh
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
while IFS= read -r line; do
  case "$line" in
    *control_response*) continue ;;
  esac
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_plan","name":"ExitPlanMode","input":{"plan":"# Ship hello\\n\\n1. Append to the README"}}]},"session_id":"%s"}\n' "$sid"
  printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_plan","content":"approved","is_error":false}]},"session_id":"%s"}\n' "$sid"
  printf 'ready\n' >> README.md
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"E2E_BUILT"}]},"session_id":"%s"}\n' "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"E2E_BUILT","session_id":"%s","num_turns":1,"total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}\n' "$sid"
done
"##;
/// The extras' turns: every message gets a plain reply.
const EXTRAS_STUB: &str = r##"#!/bin/sh
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id|--resume) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
while IFS= read -r line; do
  case "$line" in
    *control_response*) continue ;;
  esac
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"E2E_EXTRAS_REPLY"}]},"session_id":"%s"}\n' "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}\n' "$sid"
done
"##;
const ORACLE_ID: &str = "e2e-oracle";

struct Run {
    io: Io,
    cx: TestAppContext,
    window: AnyWindowHandle,
    desktop: Entity<Desktop>,
    /// Starts the sessions, as the scenarios do; it never announces, so its turns are unattributed.
    client: Arc<RpcClient>,
    /// Announced as another device: it reads the log, watches, and sends a foreign turn.
    oracle: Arc<RpcClient>,
    desktop_id: String,
    /// Each session's worktree, which the rows' relative paths are read against.
    worktrees: BTreeMap<String, String>,
}

impl Run {
    /// Pumps the foreground until `done` holds or `within` passes; returns the last dump.
    fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> (bool, Value) {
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
        }
    }

    /// One frame, so what the list was last given is what it painted.
    fn draw(&mut self) {
        self.cx.run_until_parked();
        let _ = self.window.update(&mut self.cx, |_, window, cx| {
            let _ = window.draw(cx);
        });
    }

    /// The rows the transcript painted last frame; `None` before it painted the latest ones.
    fn painted(&mut self) -> Option<Vec<Row>> {
        let tab = self.tab()?;
        self.cx.read(|cx| {
            let view = tab.read(cx).view.clone()?;
            let transcript = view.read(cx).transcript.clone();
            transcript.read(cx).painted_rows().map(<[Row]>::to_vec)
        })
    }

    /// The rows an independent fold gives, for a desktop at rest with this client's id.
    fn expected(&self, id: &str, folded: &SessionView, harness: Harness) -> Vec<Row> {
        let cwd = self.worktrees.get(id).map(String::as_str);
        let ctx = rows::Ctx {
            self_id: Some(&self.desktop_id),
            busy: false,
            naming: Naming {
                harness: Some(harness),
                mcp_servers: &folded.mcp_servers,
                cwd,
                titles: None,
            },
            harness_label: harness_label(Some(harness)),
            auth_open: store::open_auth_prompt(folded),
            compacting: false,
            agents: None,
            letters: None,
            replaced: false,
        };
        rows::build(&folded.items, None, None, ctx).rows
    }

    fn dump(&mut self) -> Value {
        let desktop = self.desktop.clone();
        self.cx.read(|cx| desktop.read(cx).dump(cx))
    }

    /// The session tab shown in the focused pane.
    fn tab(&mut self) -> Option<Entity<SessionTab>> {
        let desktop = self.desktop.clone();
        self.cx.read(|cx| desktop.read(cx).session_tab(cx))
    }

    fn model(&mut self) -> Entity<SessionModel> {
        let tab = self.tab().expect("a session tab is shown");
        self.cx
            .read(|cx| tab.read(cx).model().cloned())
            .expect("its session is open")
    }

    fn act(&mut self, f: impl FnOnce(&mut SessionModel, &mut gpui::Context<SessionModel>)) {
        let model = self.model();
        model.update(&mut self.cx, f);
        self.cx.run_until_parked();
    }

    /// Pumps until the model's items satisfy `done`.
    fn until(&mut self, done: impl Fn(&[TranscriptItem]) -> bool) -> (bool, Value) {
        let deadline = Instant::now() + SETTLE;
        loop {
            let (_, dump) = self.wait(Duration::ZERO, |_| true);
            let ok = done(&self.items());
            if ok || Instant::now() >= deadline {
                return (ok, dump);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn items(&mut self) -> Vec<TranscriptItem> {
        let model = self.model();
        self.cx.read(|cx| {
            model
                .read(cx)
                .entry()
                .map(|e| e.view.items.clone())
                .unwrap_or_default()
        })
    }

    fn composer(&mut self) -> Option<Entity<Composer>> {
        let tab = self.tab()?;
        self.cx.read(|cx| {
            let view = tab.read(cx).view.clone()?;
            Some(view.read(cx).composer.clone())
        })
    }

    /// Typed into whatever holds focus, as an IME commit arrives; `type_text` goes to the composer
    /// whether it has focus or not.
    fn type_focused(&mut self, text: &str) {
        let mut vcx = VisualTestContext::from_window(self.window, &self.cx);
        vcx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn type_text(&mut self, text: &str) -> bool {
        let Some(composer) = self.composer() else {
            return false;
        };
        self.window
            .update(&mut self.cx, |_, window, cx| {
                composer.update(cx, |c, cx| c.type_text(text, window, cx))
            })
            .is_ok()
    }

    /// Types `text` into the open session's composer and clicks its send button.
    fn compose(&mut self, text: &str) -> bool {
        self.type_text(text) && self.press("composer:send")
    }

    fn dump_after_enter(&mut self, text: &str, now: bool) -> Value {
        if !self.type_text(text) {
            return Value::Null;
        }
        self.draw();
        let enter = match (now, cfg!(target_os = "macos")) {
            (false, _) => "enter",
            (true, true) => "cmd-enter",
            (true, false) => "ctrl-enter",
        };
        // Its return says only whether a handler stopped propagation; the chip is the evidence.
        let _ = self.window.update(&mut self.cx, |_, window, cx| {
            window.dispatch_keystroke(Keystroke::parse(enter).expect("an enter keystroke"), cx)
        });
        let dump = self.dump();
        self.cx.run_until_parked();
        dump
    }

    /// A `commands.ts` command's default chord, through the keymap; whether a handler took it.
    fn chord(&mut self, id: &str) -> bool {
        let mac = cfg!(target_os = "macos");
        let cmd = keymap::command(id).expect("a command id");
        let chord = keymap::chords(cmd, mac)[0];
        let keystroke = keymap::keystroke(chord, mac);
        let os = if mac {
            gpui::OperatingSystem::Mac
        } else {
            gpui::OperatingSystem::Linux
        };
        let key = Keystroke::parse_with_os(&keystroke, os).expect("a keystroke");
        let handled = self
            .window
            .update(&mut self.cx, |_, window, cx| {
                window.dispatch_keystroke(key, cx)
            })
            .unwrap_or(false);
        self.cx.run_until_parked();
        handled
    }

    /// Typed into whatever has focus, as an IME commit would arrive.
    fn input(&mut self, text: &str) {
        VisualTestContext::from_window(self.window, &self.cx).simulate_input(text);
        self.cx.run_until_parked();
    }

    /// A keystroke to whatever has focus; whether a handler took it.
    fn key(&mut self, keystroke: &'static str) -> bool {
        let key = Keystroke::parse(keystroke).expect("a keystroke");
        let handled = self
            .window
            .update(&mut self.cx, |_, window, cx| {
                window.dispatch_keystroke(key, cx)
            })
            .unwrap_or(false);
        self.cx.run_until_parked();
        handled
    }

    fn key_press(&mut self, keystroke: &'static str) {
        let key = Keystroke::parse(keystroke).expect("a keystroke");
        let _ = self.window.update(&mut self.cx, |_, window, cx| {
            let _ = window.dispatch_event(
                PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: key.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            let _ = window.dispatch_event(
                PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke: key }),
                cx,
            );
        });
        self.cx.run_until_parked();
    }

    /// Clicks a tracked element once a frame has painted it.
    fn press(&mut self, id: &str) -> bool {
        self.draw();
        let pressed = self.click(id);
        self.cx.run_until_parked();
        pressed
    }

    /// Whether a tracked element painted inside the window, so the person can see it. A row
    /// scrolled out of the transcript is clipped, so the tracker holds no bounds for it at all.
    fn on_screen(&mut self, id: &str) -> bool {
        self.draw();
        let bounds = self.cx.read(|cx| Tracker::find(cx, id));
        let height = self
            .window
            .update(&mut self.cx, |_, window, _| window.bounds().size.height)
            .expect("the window is open");
        bounds.is_some_and(|b| b.origin.y >= px(0.) && b.origin.y < height)
    }

    fn click(&mut self, id: &str) -> bool {
        let aim = self
            .window
            .update(&mut self.cx, |_, window, cx| {
                drive::press_id(window, id, MouseButton::Left, cx)
            })
            .ok()
            .flatten();
        landed(id, aim)
    }

    /// cmd/ctrl-V of a one-pixel PNG in the focused composer, as a screenshot paste is.
    fn paste_image(&mut self) -> bool {
        let Some(composer) = self.composer() else {
            return false;
        };
        let png = hyprlayer_client::attachments::encode_png(1, 1, &[255, 0, 0, 255])
            .expect("encode a pixel");
        self.cx
            .write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
                ImageFormat::Png,
                png,
            )));
        let paste = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        };
        let pasted = self
            .window
            .update(&mut self.cx, |_, window, cx| {
                composer.update(cx, |c, cx| c.focus(window, cx));
                window.dispatch_keystroke(Keystroke::parse(paste).expect("a paste keystroke"), cx)
            })
            .unwrap_or(false);
        self.cx.run_until_parked();
        pasted
    }

    /// Finder's drop of `paths` on the composer's input, through the OS file-drop events.
    fn drop_files(&mut self, paths: Vec<std::path::PathBuf>) -> bool {
        self.draw();
        let bounds = self.cx.read(|cx| Tracker::find(cx, "composer:input"));
        let dropped = bounds.is_some_and(|b| {
            self.window
                .update(&mut self.cx, |_, window, cx| {
                    drive::drop_paths(window, b.center(), paths, cx)
                })
                .is_ok()
        });
        self.cx.run_until_parked();
        dropped
    }

    /// Drags from inside `from`'s first line to inside `to`'s last, then copies as a user would.
    fn select_and_copy(&mut self, from: &str, to: &str) -> Option<String> {
        self.draw();
        let (a, b) = self
            .cx
            .read(|cx| Some((Tracker::find(cx, from)?, Tracker::find(cx, to)?)))?;
        let start = a.origin + point(px(1.), px(4.));
        let end = point(b.left() + px(100.), b.bottom() - px(4.));
        let copy = if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        };
        self.cx
            .write_to_clipboard(ClipboardItem::new_string("nothing copied".into()));
        self.window
            .update(&mut self.cx, |_, window, cx| {
                let (modifiers, button) = (Modifiers::default(), MouseButton::Left);
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button,
                        position: start,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: end,
                        pressed_button: Some(button),
                        modifiers,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button,
                        position: end,
                        modifiers,
                        click_count: 1,
                    }),
                    cx,
                );
            })
            .ok()?;
        self.draw();
        self.window
            .update(&mut self.cx, |_, window, cx| {
                let key = Keystroke::parse(copy).expect("a copy keystroke");
                window.dispatch_keystroke(key, cx)
            })
            .ok()?;
        self.cx.run_until_parked();
        self.cx.read_from_clipboard().and_then(|item| item.text())
    }

    /// Shows the session's workstream, opens or focuses its tab from the status bar's sessions
    /// popover once it is listed, and waits for the attach.
    fn open(&mut self, id: &str) -> (bool, Value) {
        let (row, popover) = (format!("sessions:{id}"), "sessions-popover");
        self.show_workstream_of(id);
        self.draw();
        if !painted(&self.dump(), popover) {
            self.press("status-sessions");
        }
        let (listed, _) = self.wait(SETTLE, |d| painted(d, &row));
        let clicked = listed && self.press(&row);
        let (attached, dump) = self.wait(SETTLE, |d| {
            d["session"]["id"] == id && d["session"]["link"] == "attached"
        });
        (clicked && attached, dump)
    }

    /// The page of the workstream `id` runs in, with the session's tab opened in the same update,
    /// so the page's first sight adopts nothing and the tab is this desktop's own.
    fn show_workstream_of(&mut self, id: &str) {
        let oracle = self.oracle.clone();
        let rows = self.io.handle().block_on(async move {
            oracle
                .list_active_sessions()
                .await
                .expect("list_active_sessions")
        });
        let Some(row) = rows.into_iter().find(|a| a.session.id == id) else {
            return;
        };
        let (ws, stage) = (row.workstream.id.clone(), row.session.stage.as_str());
        let route = Route::workstream(&row.workstream.project_path, &ws);
        // The desktop drops a route to a workstream its own list doesn't hold yet.
        self.wait(SETTLE, |d| {
            (d["lists"]["workstreams"].as_array().into_iter().flatten())
                .any(|w| w["key"] == ws.as_str())
        });
        let desktop = self.desktop.clone();
        let nav = self.cx.read(|cx| desktop.read(cx).navigation.clone());
        nav.update(&mut self.cx, |n, cx| {
            n.select_agent_tab(&ws, id, stage, cx);
            n.go(route, cx);
        });
        self.cx.run_until_parked();
    }

    /// Whether the server lists `id` in `ws`, and with an archive stamp.
    fn row(&self, ws: &str, id: &str) -> Option<bool> {
        let (oracle, ws) = (self.oracle.clone(), ws.to_string());
        let rows = self
            .io
            .handle()
            .block_on(async move { oracle.list_sessions(ws).await.expect("list_sessions") });
        rows.iter()
            .find(|s| s.id == id)
            .map(|s| s.archived_at.is_some())
    }

    fn log(&self, id: &str) -> Vec<SessionLogEntry> {
        let (oracle, id) = (self.oracle.clone(), id.to_string());
        self.io.handle().block_on(async move {
            let mut rows = Vec::new();
            let mut cursor = LogCursor::Empty;
            loop {
                let page = oracle
                    .list_session_turns(id.clone(), cursor, 500)
                    .await
                    .expect("list_session_turns");
                rows.extend(page.entries);
                cursor = page.next_cursor;
                if page.remaining == 0 {
                    return rows;
                }
            }
        })
    }

    fn folded(&self, id: &str) -> SessionView {
        fold_log(&self.log(id), |_, _| {})
    }

    /// Waits for the model to rest with its items equal to the oracle's fold (`projection`) and
    /// its transcript to paint the rows that fold gives.
    fn settle(&mut self, id: &str, rest: impl Fn(&Value) -> bool) -> Settled {
        let deadline = Instant::now() + SETTLE;
        loop {
            self.draw();
            let (_, dump) = self.wait(Duration::ZERO, |_| true);
            let resting = rest(&dump["session"]);
            if resting || Instant::now() >= deadline {
                let folded = self.folded(id);
                let settled = Settled {
                    live: self.items(),
                    painted: self.painted(),
                    expected: self.expected(id, &folded, Harness::Claude),
                    folded: folded.items,
                    dump,
                };
                if (resting && settled.equal() && settled.rows_equal())
                    || Instant::now() >= deadline
                {
                    return settled;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn start(
        &mut self,
        j: &mut Journey,
        ws: &str,
        stage: Stage,
        input: &str,
        mode: Option<PermissionMode>,
    ) -> String {
        self.start_on(j, ws, stage, input, mode, (Harness::Claude, None))
    }

    fn start_on(
        &mut self,
        j: &mut Journey,
        ws: &str,
        stage: Stage,
        input: &str,
        mode: Option<PermissionMode>,
        (harness, model): (Harness, Option<&str>),
    ) -> String {
        let client = self.client.clone();
        self.io.handle().block_on(async {
            let (session, _prompt, _stream, events) = client
                .start_stage_session_stream(
                    ws.to_string(),
                    stage,
                    input.into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(harness),
                        model: model.map(str::to_string),
                        permission_mode: mode,
                        ..Default::default()
                    },
                )
                .await
                .expect("start_stage_session");
            j.call(
                &client,
                Request::LaunchAndConverse {
                    session_id: session.id.clone(),
                },
            )
            .await
            .expect("launch_and_converse");
            drop(events);
            session.id
        })
    }

    /// The ids the server runs now.
    fn live(&self) -> Vec<String> {
        let oracle = self.oracle.clone();
        self.io.handle().block_on(async move {
            let rows = oracle
                .list_active_sessions()
                .await
                .expect("list_active_sessions");
            rows.into_iter().map(|a| a.session.id).collect()
        })
    }

    /// Waits for the server to stop running `id`; whether its row is archived after.
    fn ended(&mut self, ws: &str, id: &str, archived: bool) -> bool {
        let deadline = Instant::now() + SETTLE;
        loop {
            self.cx.run_until_parked();
            let (oracle, ws) = (self.oracle.clone(), ws.to_string());
            let rows = self
                .io
                .handle()
                .block_on(async move { oracle.list_sessions(ws).await.expect("list_sessions") });
            let row_archived = rows
                .iter()
                .find(|s| s.id == id)
                .is_some_and(|s| s.archived_at.is_some());
            if !self.live().iter().any(|l| l == id) && row_archived == archived {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// A child `parent` spawns through `spawn_agent`, under the parent's launch env.
    fn spawn_child(&self, sandbox: &Sandbox, parent: &str) -> String {
        let args = json!({ "prompt": "E2E_CHILD", "title": "Child" });
        text(
            &self.agent_calls(sandbox, parent, "spawn_agent", args),
            "/sessionId",
        )
    }

    fn open_asks_elsewhere(&self, id: &str) -> Option<usize> {
        self.io
            .handle()
            .block_on(
                self.oracle
                    .list_session_turns(id.to_string(), LogCursor::Tail, 1),
            )
            .expect("another device's tail read")
            .open_request_ids
            .map(|ids| ids.len())
    }

    fn agent_calls(&self, sandbox: &Sandbox, parent: &str, tool: &str, args: Value) -> Value {
        self.io.handle().block_on(async {
            let token =
                || !env_var(&agent_env(sandbox, parent), "HYPRLAYER_AGENT_TOKEN").is_empty();
            eventually(SETTLE, token).await;
            let mut mcp = McpDriver::start(&agent_env(sandbox, parent), false);
            mcp.initialize("2025-06-18").await;
            let answer = mcp.call(tool, args).await;
            serde_json::from_str(&tool_text(&answer)).unwrap_or_default()
        })
    }

    /// The new workstream's id and worktree.
    fn workstream(&mut self, j: &mut Journey, project: &str, title: &str) -> (String, String) {
        let client = self.client.clone();
        let view = self
            .io
            .handle()
            .block_on(create_workstream(j, &client, project, title));
        (text(&view, "/item/id"), text(&view, "/item/worktreePath"))
    }

    /// The viewers the server reports for `id`, polled until the desktop is among them.
    fn viewers(&self, id: &str, desktop: &str) -> Vec<String> {
        let (oracle, id, desktop) = (self.oracle.clone(), id.to_string(), desktop.to_string());
        self.io.handle().block_on(async move {
            let deadline = tokio::time::Instant::now() + SETTLE;
            loop {
                let replies = oracle
                    .watch_sessions(vec![WatchedSession {
                        session_id: id.clone(),
                        rev: 0,
                    }])
                    .await
                    .expect("watch_sessions");
                let mut viewers: Vec<String> = replies
                    .iter()
                    .flat_map(|r| r.viewers.iter().map(|v| v.client_id.clone()))
                    .collect();
                viewers.sort();
                if viewers.contains(&desktop) || tokio::time::Instant::now() >= deadline {
                    return viewers;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    }
}

struct Settled {
    live: Vec<TranscriptItem>,
    folded: Vec<TranscriptItem>,
    /// What the transcript painted, and what the oracle's fold gives.
    painted: Option<Vec<Row>>,
    expected: Vec<Row>,
    dump: Value,
}

impl Settled {
    fn equal(&self) -> bool {
        projection(&self.live) == projection(&self.folded)
    }

    fn rows_equal(&self) -> bool {
        self.painted.as_ref() == Some(&self.expected)
    }

    fn interrupted_rows(&self) -> usize {
        self.painted
            .iter()
            .flatten()
            .filter(|row| row.kind() == "interrupted")
            .count()
    }

    fn sent_now_cuts(&self) -> usize {
        self.live
            .iter()
            .filter(|it| {
                it.kind
                    == ItemKind::Interrupted {
                        cut_by: Some(CutBy::SendNow),
                    }
            })
            .count()
    }

    /// Kinds and the window on success; both row lists on a mismatch.
    fn row_evidence(&self) -> Value {
        let kinds = |rows: &[Row]| rows.iter().map(Row::kind).collect::<Vec<_>>();
        let mut ev = json!({
            "rows": self.expected.len(),
            "kinds": kinds(&self.expected),
            "window": { "start": self.dump["session"]["window"]["start"] },
        });
        if !self.rows_equal() {
            ev["painted"] = json!(self.painted);
            ev["expected"] = json!(self.expected);
        }
        ev
    }

    /// The seqs the model shows are the log's: the projection leaves them out.
    fn seqs_agree(&self) -> bool {
        self.live.len() == self.folded.len()
            && self
                .live
                .iter()
                .zip(&self.folded)
                .all(|(l, f)| l.seq.is_none_or(|seq| f.seq == Some(seq)))
    }

    fn evidence(&self) -> Value {
        let mut ev = json!({ "items": self.live.len(), "kinds": kinds(&self.live) });
        if !self.equal() {
            ev["live"] = json!(projection(&self.live));
            ev["folded"] = json!(projection(&self.folded));
        }
        ev
    }

    fn hashes(&self) -> Value {
        json!({ "live": self.dump["session"]["items"], "folded": hashes(&self.folded) })
    }
}

/// An item as the oracle can know it. A live row the desktop sent or streamed keeps no seq, its
/// own clock and no author (TS's reducer does the same), so those three are left out.
fn projection(items: &[TranscriptItem]) -> Vec<String> {
    items
        .iter()
        .map(|it| {
            let mut value = serde_json::to_value(it).expect("encode an item");
            let map = value.as_object_mut().expect("an item is an object");
            for key in ["seq", "createdAt", "author"] {
                map.remove(key);
            }
            canon(&value)
        })
        .collect()
}

fn without_ids_and_origin(rows: Value) -> Value {
    match rows {
        Value::Array(rows) => rows.into_iter().map(without_ids_and_origin).collect(),
        Value::Object(row) => row
            .into_iter()
            .filter(|(key, _)| !["id", "seq", "createdAt", "author"].contains(&key.as_str()))
            .map(|(key, value)| (key, without_ids_and_origin(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        value => value,
    }
}

fn replies_and_streaming(items: &[TranscriptItem]) -> Vec<(&str, bool)> {
    items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Assistant {
                text, streaming, ..
            } => Some((text.as_str(), *streaming)),
            _ => None,
        })
        .collect()
}

fn hashes(items: &[TranscriptItem]) -> Value {
    let mut view = hyprlayer_client::session::SessionView::new(hyprlayer_core::SessionState::Idle);
    view.items = items.to_vec();
    json!(snapshot(&view).items)
}

fn kinds(items: &[TranscriptItem]) -> Vec<&'static str> {
    items
        .iter()
        .map(hyprlayer_desktop::features::session::model::kind)
        .collect()
}

/// The focused pane's tab strip badge id.
fn badge(dump: &Value, kind: &str) -> String {
    format!("badge-{kind}:{}", dump["extras"]["badges"]["pane"])
}

fn painted(dump: &Value, id: &str) -> bool {
    dump["painted"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|p| p.as_str() == Some(id)))
}

/// Idle on a live stream: nothing queued, asked or held.
/// The focused pane's active tab's dot, as the shell reports it.
fn active_dot(dump: &Value) -> Value {
    let tabs = &dump["shell"]["tabs"];
    let focused = tabs["focused"].as_u64();
    let pane = (tabs["panes"].as_array().into_iter().flatten())
        .find(|p| p["id"].as_u64() == focused && focused.is_some());
    let active = pane.and_then(|p| p["active"].as_u64());
    (pane
        .into_iter()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten()))
    .find(|t| t["id"].as_u64() == active && active.is_some())
    .map_or(Value::Null, |t| t["dot"].clone())
}

fn last_kind(dump: &Value) -> &Value {
    dump["session"]["kinds"]
        .as_array()
        .and_then(|kinds| kinds.last())
        .unwrap_or(&Value::Null)
}

/// The origin the tab holding `session` kept, as `agentTabsSeen` keeps it.
fn tab_origin(dump: &Value, session: &str) -> Option<String> {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
    .find(|t| t["key"].as_str() == Some(session))?["origin"]
        .as_str()
        .map(str::to_string)
}

fn at_rest(s: &Value) -> bool {
    s["link"] == "attached"
        && s["streaming"] == false
        && matches!(s["state"].as_str(), Some("running" | "idle"))
        && s["queued"].as_array().is_some_and(Vec::is_empty)
        && s["phase"] == "inSync"
        && s["pendingPermission"].is_null()
        && s["pendingQuestion"].is_null()
}

fn says(items: &[TranscriptItem], reply: &str) -> bool {
    (items.iter()).any(|it| matches!(&it.kind, ItemKind::Assistant { text, .. } if text == reply))
}

fn answers(items: &[TranscriptItem], asked: &str) -> Vec<String> {
    items
        .iter()
        .skip_while(|it| !matches!(&it.kind, ItemKind::User { text, .. } if text == asked))
        .filter_map(|it| match &it.kind {
            ItemKind::User { text, .. } => Some(text.clone()),
            ItemKind::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn user_texts(items: &[TranscriptItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn open_asks(items: &[TranscriptItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Permission {
                request_id,
                decision: None,
                ..
            } => Some(request_id.clone()),
            _ => None,
        })
        .collect()
}

fn decisions(items: &[TranscriptItem]) -> Vec<Option<PermissionDecision>> {
    items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Permission { decision, .. } => Some(*decision),
            _ => None,
        })
        .collect()
}

fn tool_results(items: &[TranscriptItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Tool {
                tool_use_id,
                result: Some(_),
                ..
            } => Some(tool_use_id.clone()),
            _ => None,
        })
        .collect()
}

/// The log holds `text`'s user row and a turn end after it.
fn turn_ended(log: &[SessionLogEntry], text: &str) -> bool {
    log.iter()
        .skip_while(
            |row| !matches!(&row.event, SessionEvent::UserMessage { text: t, .. } if t == text),
        )
        .any(|row| matches!(row.event, SessionEvent::TurnDone { .. }))
}

/// The rows painted with a sign-in card, each with its card and Retry tracked.
fn auth_cards(run: &mut Run) -> Vec<String> {
    run.draw();
    let dump = run.dump();
    dump["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["auth"] == true)
        .filter_map(|r| r["id"].as_str())
        .filter(|id| {
            painted(&dump, &format!("auth:{id}")) && painted(&dump, &format!("auth:{id}:retry"))
        })
        .map(str::to_string)
        .collect()
}

/// Sends `text` signed out and waits for its card and the check that saw no login under it.
fn signed_out_card(run: &mut Run, id: &str, text: &str) -> Option<String> {
    let sent = run.compose(text);
    run.settle(id, |s| at_rest(s) && s["authSeen"] == json!([]));
    let cards = auth_cards(run);
    (sent && cards.len() == 1).then(|| cards[0].clone())
}

fn sent_count(log: &[SessionLogEntry], text: &str) -> usize {
    log.iter()
        .filter(|row| matches!(&row.event, SessionEvent::UserMessage { text: t, .. } if t == text))
        .count()
}

fn flagged_ids(items: &[TranscriptItem]) -> Vec<String> {
    items
        .iter()
        .filter(|it| {
            matches!(
                it.kind,
                ItemKind::Assistant {
                    auth_required: true,
                    ..
                }
            )
        })
        .map(|it| it.id.clone())
        .collect()
}

/// The last reply's text and auth flag.
fn last_reply(items: &[TranscriptItem]) -> Option<(String, bool)> {
    items.iter().rev().find_map(|it| match &it.kind {
        ItemKind::Assistant {
            text,
            auth_required,
            ..
        } => Some((text.clone(), *auth_required)),
        _ => None,
    })
}

fn compare(j: &mut Journey, what: &str, settled: &Settled) {
    j.note(what, settled.hashes());
    j.guard(
        "the model rests with the items a fold of the whole log gives (seq, createdAt and author aside)",
        settled.equal(),
        settled.evidence(),
    );
    j.guard(
        "every seq it shows is the log's",
        settled.seqs_agree(),
        json!({}),
    );
    j.guard(
        "its transcript paints, from the top, the rows that fold gives",
        settled.rows_equal(),
        settled.row_evidence(),
    );
}

#[test]
fn gpui_session() {
    // Stop's check runs where a step has seen the turn end, not on a timer a loaded host can lose.
    model::HOLD_STOP_CHECKS.store(true, Ordering::Relaxed);
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_session", &sandbox);
    let claude = sandbox.stage_tool("claude", claude_stubs::SESSION_LIFECYCLE);
    let opencode = env!("CARGO_BIN_EXE_opencode_stub");
    sandbox.stage_tool(
        "opencode",
        &format!("#!/bin/sh\nexec '{opencode}' \"$@\"\n"),
    );
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let oracle = io.handle().block_on(async {
        let oracle = server.connect().await;
        // Unannounced, answer rows are withheld from its reads, as from an old desktop's.
        let decodes = TARGETED_EVENTS.into_iter().map(str::to_string).collect();
        oracle
            .announce_client(ORACLE_ID.into(), "oracle".into(), decodes)
            .await
            .expect("announce the oracle");
        oracle
    });

    let proxy_dir = sandbox.root.join("proxy");
    let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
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
    let desktop_id = config.identity.client_id.clone();
    j.alias(&desktop_id, "$DESKTOP");

    let mut cx = TestAppContext::single();
    // The io thread wakes foreground tasks, which the test scheduler allows only once parking is.
    cx.executor().allow_parking();
    cx.update(shell::init);
    // TextView selection and copy go through gpui-component's Root, as `shell::open` sets it up.
    let window = cx.add_window(|window, cx| {
        let desktop = cx.new(|cx| Desktop::new(config, io.clone(), window, cx));
        Root::new(desktop, window, cx)
    });
    let root = window.root(&mut cx).expect("the window's root view");
    let desktop = root.read_with(&cx, |root, _| {
        root.view()
            .clone()
            .downcast::<Desktop>()
            .expect("the root holds the desktop")
    });
    let mut run = Run {
        io: io.clone(),
        cx,
        window: window.into(),
        desktop,
        client: client.clone(),
        oracle,
        desktop_id: desktop_id.clone(),
        worktrees: BTreeMap::new(),
    };
    // The user is at the desk; an inactive window would recap every turn through the stub.
    let _ = (run.window).update(&mut run.cx, |_, window, _| window.activate_window());

    j.step("the desktop attaches");
    let (connected, dump) = run.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    j.guard(
        "it attaches with transcript sync",
        connected && dump["transcriptSync"] == true,
        json!({ "connection": dump["connection"], "transcriptSync": dump["transcriptSync"] }),
    );
    let id_file = desktop_dir.join("config").join(NATIVE_CLIENT_ID);
    j.guard(
        "it announces its own native client id",
        std::fs::read_to_string(&id_file).is_ok_and(|id| id.trim() == desktop_id),
        json!({ "file": NATIVE_CLIENT_ID }),
    );

    // session_lifecycle
    let (ws, worktree) = run.workstream(&mut j, &project, "Session work");
    let s1 = run.start(&mut j, &ws, Stage::General, "E2E_PROMPT_ONE", None);
    run.worktrees.insert(s1.clone(), worktree);
    j.alias(&s1, "$SESSION_1");

    j.step("a session row opens its model, which folds the log and attaches");
    let (opened, _) = run.open(&s1);
    let first = run.settle(&s1, at_rest);
    j.guard(
        "the row opens the session, attached to its live harness",
        opened && first.dump["session"]["live"] == true,
        json!({ "link": first.dump["session"]["link"], "live": first.dump["session"]["live"] }),
    );
    j.guard(
        "its first turn shows",
        user_texts(&first.live) == ["E2E_PROMPT_ONE"] && kinds(&first.live).contains(&"assistant"),
        json!({ "kinds": kinds(&first.live) }),
    );
    compare(&mut j, "lifecycle.first", &first);

    j.step(
        "a permission ask is answered from its card, with a message the composer queued behind it",
    );
    let sent = run.compose("ASK_PERMISSION please");
    let (asked, dump) = run.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    j.guard(
        "the composer's send button sends what was typed",
        sent && dump["session"]["composer"]["text"] == "",
        json!({}),
    );
    let request = dump["session"]["pendingPermission"]["requestId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.guard(
        "the ask parks the turn",
        asked && dump["session"]["state"] == "awaiting_permission",
        json!({ "state": dump["session"]["state"], "tool": dump["session"]["pendingPermission"]["toolName"] }),
    );
    let queued = run.compose("E2E_QUEUED");
    let dump = run.dump();
    j.guard(
        "a message sent meanwhile waits in the queue",
        queued
            && dump["session"]["queued"]
                .as_array()
                .is_some_and(|q| q.len() == 1 && q[0]["text"] == "E2E_QUEUED"),
        json!({ "queued": dump["session"]["queued"].as_array().map(Vec::len) }),
    );
    run.press("composer:input");
    run.key_press("shift-tab");
    run.key_press("enter");
    run.draw();
    let perm_held = !run.dump()["session"]["pendingPermission"].is_null();
    j.guard(
        "Shift+Tab then Enter from the composer does not approve the permission",
        perm_held,
        json!({ "pending": perm_held }),
    );
    let allowed = run.press(&format!("permission:{request}:allow"));
    j.guard("the card's Allow once is clicked", allowed, json!({}));
    let answered = run.settle(&s1, at_rest);
    j.guard(
        "the answer resumes the turn, and its end sends the queued message",
        decisions(&answered.live) == [Some(PermissionDecision::Allow)]
            && user_texts(&answered.live).ends_with(&["E2E_QUEUED".to_string()]),
        json!({ "users": user_texts(&answered.live), "decisions": decisions(&answered.live) }),
    );
    compare(&mut j, "lifecycle.permission", &answered);

    j.step("a question is answered from its card");
    run.act(|m, cx| {
        m.send_message("ASK_QUESTION please".into(), vec![], None, cx);
    });
    let (asked, dump) = run.wait(SETTLE, |d| !d["session"]["pendingQuestion"].is_null());
    let question = &dump["session"]["pendingQuestion"];
    let request = question["requestId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let header = question["questions"][0]["header"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.guard(
        "the question parks the turn",
        asked && dump["session"]["state"] == "awaiting_question" && header == "Ship",
        json!({ "state": dump["session"]["state"], "header": header }),
    );
    let yes = question["questions"][0]["options"]
        .as_array()
        .and_then(|o| o.iter().position(|o| o["label"] == "Yes"));
    let picked = yes.is_some_and(|i| run.press(&format!("question:{request}:option:{i}")));
    run.press("composer:input");
    run.key_press("shift-tab");
    run.key_press("enter");
    run.draw();
    let question_held = !run.dump()["session"]["pendingQuestion"].is_null();
    j.guard(
        "Shift+Tab then Enter from the composer does not submit the question",
        question_held,
        json!({ "pending": question_held }),
    );
    let submitted = picked && run.press(&format!("question:{request}:submit"));
    j.guard(
        "its Yes option and Submit are clicked",
        submitted,
        json!({}),
    );
    let questioned = run.settle(&s1, at_rest);
    let harness_log = std::fs::read_to_string(sandbox.root.join("harness.log")).unwrap_or_default();
    j.guard(
        "the chosen option reaches the provider",
        harness_log.contains("Yes"),
        json!({}),
    );
    compare(&mut j, "lifecycle.question", &questioned);

    j.step(
        "a drag across the transcript selects every row it crosses, and copy takes them in order",
    );
    let rows = questioned.painted.clone().unwrap_or_default();
    let text_of = |r: &Row| match &r.body {
        rows::Body::Assistant { text, .. } => Some(text.clone()),
        rows::Body::User(u) => Some(u.text.clone()),
        _ => None,
    };
    let last = rows.iter().rposition(|r| r.kind() == "assistant");
    let first = last.and_then(|l| {
        rows[..l.saturating_sub(1)]
            .iter()
            .rposition(|r| r.kind() == "assistant")
    });
    let span: Vec<&Row> = match (first, last) {
        (Some(f), Some(l)) => rows[f..=l].iter().collect(),
        _ => Vec::new(),
    };
    let copied = match (span.first(), span.last()) {
        (Some(a), Some(b)) => run
            .select_and_copy(&format!("row:{}", a.id), &format!("row:{}", b.id))
            .unwrap_or_default(),
        _ => String::new(),
    };
    let mut at = 0;
    let in_order = !span.is_empty()
        && span
            .iter()
            .filter_map(|r| text_of(r))
            .all(|t| match copied[at..].find(&t) {
                Some(i) => {
                    at += i + t.len();
                    true
                }
                None => false,
            });
    j.guard(
        "the clipboard holds each crossed row's text, in order",
        in_order,
        json!({ "kinds": span.iter().map(|r| r.kind()).collect::<Vec<_>>(), "copied": copied }),
    );

    j.step("another device's turn waits for a pull");
    let before = run.items().len();
    io.handle()
        .block_on(run.oracle.send_user_message(
            s1.clone(),
            "E2E_FOREIGN".into(),
            vec![],
            None,
            None,
            None,
        ))
        .expect("the oracle sends");
    let ended = |run: &Run| {
        run.log(&s1)
            .iter()
            .rev()
            .take_while(|row| !matches!(row.event, SessionEvent::UserMessage { .. }))
            .any(|row| matches!(row.event, SessionEvent::TurnDone { .. }))
    };
    let deadline = Instant::now() + SETTLE;
    while !ended(&run) && Instant::now() < deadline {
        run.wait(Duration::from_millis(100), |_| false);
    }
    let (behind, dump) = run.wait(SETTLE, |d| d["session"]["phase"] == "behind");
    let notice_count = dump["session"]["composer"]["noticeCount"].as_u64();
    j.guard(
        "the desktop holds it: behind, counting one new turn, and none of it shown",
        behind && notice_count == Some(1) && run.items().len() == before,
        json!({ "phase": dump["session"]["phase"], "noticeCount": notice_count }),
    );
    run.act(|m, cx| m.pull_now(cx));
    let pulled = run.settle(&s1, at_rest);
    j.guard(
        "a pull applies it",
        user_texts(&pulled.live).ends_with(&["E2E_FOREIGN".to_string()]),
        json!({ "users": user_texts(&pulled.live) }),
    );
    compare(&mut j, "lifecycle.foreign", &pulled);

    j.step("Stop on an idle session interrupts without a kill");
    run.act(|m, cx| m.stop(cx));
    run.act(|m, cx| m.stop_due(cx));
    // Pumped, so a kill from the interrupt or the check lands before the settle.
    run.wait(Duration::from_secs(4), |_| false);
    let stopped = run.settle(&s1, at_rest);
    j.guard(
        "the session is still live after the check",
        stopped.dump["session"]["live"] == true && stopped.dump["session"]["link"] == "attached",
        json!({ "state": stopped.dump["session"]["state"] }),
    );
    compare(&mut j, "lifecycle.stop", &stopped);

    j.step("the server counts the GPUI client a viewer");
    let viewers = run.viewers(&s1, &desktop_id);
    // Named before sorting: the desktop's id is random, so its raw order is too.
    let mut named: Vec<&str> = viewers
        .iter()
        .map(|v| {
            if *v == desktop_id {
                "desktop"
            } else {
                v.as_str()
            }
        })
        .collect();
    named.sort();
    j.guard(
        "watch_sessions names the desktop's client id",
        viewers.contains(&desktop_id),
        json!({ "viewers": named }),
    );
    let dump = run.dump();
    j.guard(
        "the desktop sent the watch itself",
        dump["watches"].as_u64().is_some_and(|n| n > 0),
        json!({}),
    );
    let (present, dump) = run.wait(SETTLE, |d| {
        d["extras"]["badges"]["presence"] == 2 && painted(d, &badge(d, "presence"))
    });
    j.guard(
        "the tab strip's presence badge counts both clients",
        present,
        json!({ "clients": dump["extras"]["badges"]["presence"] }),
    );

    j.step("an agent-spawned session's closed tab only detaches, and its reopen folds to the same items, hash for hash");
    sandbox.restage_binary(&claude, Path::new(env!("CARGO_BIN_EXE_goal_claude")));
    let client = run.client.clone();
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let (ws, worktree) = run.workstream(&mut j, &project, "Spawns");
    let parent = run.start(&mut j, &ws, Stage::General, "E2E_PARENT", None);
    j.alias(&parent, "$PARENT");
    let child = run.spawn_child(&sandbox, &parent);
    j.alias(&child, "$CHILD");
    run.worktrees.insert(child.clone(), worktree);
    let (opened, spawned) = run.open(&child);
    let origin = tab_origin(&spawned, &child);
    j.guard(
        "the spawned session's tab keeps `agent` as its origin, so closing it needs no listed row",
        origin.as_deref() == Some("agent"),
        json!({ "origin": origin }),
    );
    let (badged, badge_dump) = run.wait(SETTLE, |d| {
        d["extras"]["badges"]["spawnedBy"].is_string() && painted(d, &badge(d, "spawned-by"))
    });
    let parent_row = io
        .handle()
        .block_on(run.oracle.list_sessions(ws.clone()))
        .expect("list_sessions")
        .into_iter()
        .find(|s| s.id == parent);
    let parent_name = parent_row.and_then(|s| s.title.or(s.preview));
    let closed = run.chord("tab.close") && run.dump()["session"].is_null();
    let live = run.live().contains(&child);
    j.guard(
        "tab.close's chord closes the spawned session's tab, and the server still runs it",
        opened && closed && live,
        json!({ "opened": opened, "closed": closed, "live": live }),
    );
    let from = badge_dump["extras"]["badges"]["spawnedBy"].as_str();
    j.guard(
        "its tab strip's badge names the session that spawned it",
        badged && from.is_some() && from == parent_name.as_deref(),
        json!({ "from": from }),
    );
    let (reopened, _) = run.open(&child);
    let again = run.settle(&child, at_rest);
    let hashes = again.hashes();
    j.note("spawned.reopened", hashes.clone());
    j.guard(
        "the reopen attaches, and its snapshot items equal the oracle's",
        reopened && hashes["live"] == hashes["folded"],
        json!({ "items": again.live.len() }),
    );
    compare(&mut j, "spawned.reopened", &again);

    j.step("a turn another agent stopped says so in the chat");
    goal_stub::control_for(&sandbox, &child, "slow", "");
    run.compose("E2E_LONG_TURN");
    run.wait(SETTLE, |d| d["session"]["streaming"] == true);
    run.until(|items| says(items, "working"));
    run.agent_calls(
        &sandbox,
        &parent,
        "stop_agent",
        json!({ "session_id": child }),
    );
    let stopped = run.settle(&child, at_rest);
    j.guard(
        "the turn's end is an interrupted row",
        stopped.interrupted_rows() == 1,
        json!({ "rows": stopped.interrupted_rows() }),
    );

    j.step("a kill through the model ends the stream");
    run.act(|m, cx| m.kill(cx));
    let (ended, dump) = run.wait(SETTLE, |d| {
        d["session"]["link"] == "detached" && d["session"]["live"] == false
    });
    j.guard(
        "the exit detaches the stream and ends the view",
        ended && dump["session"]["state"] == "killed",
        json!({ "state": dump["session"]["state"], "link": dump["session"]["link"] }),
    );

    // parallel_permission_asks
    sandbox.restage_script(&claude, claude_stubs::PARALLEL_ASKS);
    let (ws, worktree) = run.workstream(&mut j, &project, "Parallel asks");
    let s2 = run.start(&mut j, &ws, Stage::General, "PARALLEL_ASKS", None);
    run.worktrees.insert(s2.clone(), worktree);
    j.alias(&s2, "$SESSION_2");

    j.step("two parallel asks for one tool open in the model");
    let (opened, _) = run.open(&s2);
    let (asked, _) = run.until(|items| open_asks(items) == ["req-a", "req-b"]);
    let open = open_asks(&run.items());
    j.guard(
        "both asks are open, each its own card",
        opened && asked && open == ["req-a", "req-b"],
        json!({ "open": open }),
    );

    j.step("answering one leaves the other waiting");
    run.act(|m, cx| m.respond_permission("req-a", true, None, cx));
    let (one, dump) = run.until(|items| tool_results(items) == ["toolu_a"]);
    j.guard(
        "only the answered call returns; the session still waits on the other",
        one && dump["session"]["state"] == "awaiting_permission"
            && open_asks(&run.items()) == ["req-b"],
        json!({ "results": tool_results(&run.items()), "state": dump["session"]["state"] }),
    );
    run.act(|m, cx| m.respond_permission("req-b", true, None, cx));
    let both = run.settle(&s2, at_rest);
    j.guard(
        "the second call returns and the turn ends",
        tool_results(&both.live) == ["toolu_a", "toolu_b"],
        json!({ "results": tool_results(&both.live) }),
    );
    compare(&mut j, "parallel.asks", &both);

    j.step("an MCP server's ask for input is declined");
    run.act(|m, cx| {
        m.send_message("ELICIT".into(), vec![], None, cx);
    });
    let elicited = run.settle(&s2, |s| {
        at_rest(s)
            && s["kinds"]
                .as_array()
                .is_some_and(|k| k.len() > both.live.len())
    });
    j.guard(
        "the call returns and the turn ends",
        tool_results(&elicited.live).contains(&"toolu_e".to_string()),
        json!({ "results": tool_results(&elicited.live) }),
    );
    compare(&mut j, "parallel.elicit", &elicited);

    // plan_mode
    sandbox.restage_script(&claude, claude_stubs::PLAN_MODE);
    let (ws, worktree) = run.workstream(&mut j, &project, "Plan work");
    let s3 = run.start(
        &mut j,
        &ws,
        Stage::General,
        "E2E_PROMPT_ONE",
        Some(PermissionMode::Plan),
    );
    run.worktrees.insert(s3.clone(), worktree);
    j.alias(&s3, "$SESSION_3");

    j.step("a plan-mode session opens in plan mode");
    let (opened, _) = run.open(&s3);
    let planned = run.settle(&s3, at_rest);
    j.guard(
        "the model takes the session's own mode",
        opened && planned.dump["session"]["permissionMode"] == "plan",
        json!({ "mode": planned.dump["session"]["permissionMode"] }),
    );
    compare(&mut j, "plan.first", &planned);

    j.step("the agent's ExitPlanMode is allowed through the model");
    run.act(|m, cx| {
        m.send_message("EXIT_PLAN now".into(), vec![], None, cx);
    });
    let (asked, dump) = run.wait(SETTLE, |d| {
        d["session"]["pendingPermission"]["toolName"] == "ExitPlanMode"
    });
    let request = dump["session"]["pendingPermission"]["requestId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.guard("ExitPlanMode asks first", asked, json!({}));

    j.step("a message queued behind the ask outlives a switch to another session and back");
    let queued = run.compose("E2E_KEPT");
    let (away, _) = run.open(&s2);
    let (back, dump) = run.open(&s3);
    let session = &dump["session"];
    j.guard(
        "it is still queued, behind the same ask, when the session opens again",
        queued
            && away
            && back
            && session["queued"]
                .as_array()
                .is_some_and(|q| q.len() == 1 && q[0]["text"] == "E2E_KEPT")
            && session["pendingPermission"]["requestId"] == request.as_str(),
        json!({ "queued": session["queued"].as_array().map(Vec::len), "state": session["state"] }),
    );
    run.act(|m, cx| m.respond_permission(&request, true, None, cx));
    let exited = run.settle(&s3, |s| at_rest(s) && s["permissionMode"] == "default");
    j.guard(
        "the model hears the harness leave plan mode",
        exited.dump["session"]["permissionMode"] == "default",
        json!({ "mode": exited.dump["session"]["permissionMode"] }),
    );
    let logged = run
        .log(&s3)
        .iter()
        .filter(|row| {
            matches!(&row.event, SessionEvent::UserMessage { text, .. } if text == "E2E_KEPT")
        })
        .count();
    j.guard(
        "the ask's turn ends and sends the kept message once",
        logged == 1 && user_texts(&exited.live).ends_with(&["E2E_KEPT".to_string()]),
        json!({ "logged": logged, "users": user_texts(&exited.live) }),
    );
    compare(&mut j, "plan.exit", &exited);

    j.step("an inline plan takes the aside's Plan segment, with no affordance that names a file");
    run.act(|m, cx| {
        m.send_message("PRESENT_PLAN now".into(), vec![], None, cx);
    });
    run.settle(&s3, at_rest);
    // `usePlanKey` takes the inline key too, so the aside offers a Plan segment for it.
    let (inlined, dump) = run.wait(SETTLE, |d| d["shell"]["aside"]["view"] == "plan");
    let panel = dump["shell"]["aside"]["plan"].clone();
    j.guard(
        "the aside opens on the plan the session presented and reads its phases, and the panel \
         offers neither a file action nor a write",
        inlined
            && dump["shell"]["aside"]["segments"] == json!(["plan", "changes"])
            && panel["title"] == "Hello plan"
            && panel["file"].is_null()
            && panel["phases"].as_array().map(Vec::len) == Some(2)
            && panel["goalAction"].is_null()
            && panel["phaseActions"] == json!([])
            && panel["approve"].is_null(),
        json!({
            "segments": dump["shell"]["aside"]["segments"],
            "title": panel["title"],
            "file": panel["file"],
            "phases": panel["phases"].as_array().map(Vec::len),
            "approve": panel["approve"],
        }),
    );

    j.step("switching to a finished tab with an inline plan shows its plan at once");
    // Another session presents its own plan, so the aside's Plan view is rebuilt on the way back.
    let other = run.start(
        &mut j,
        &ws,
        Stage::General,
        "PRESENT_PLAN now",
        Some(PermissionMode::Plan),
    );
    j.alias(&other, "$SESSION_3_PEER");
    let (peer, _) = run.open(&other);
    run.settle(&other, at_rest);
    let (planned, _) = run.wait(SETTLE, |d| {
        d["shell"]["aside"]["view"] == "plan"
            && d["shell"]["aside"]["plan"]["title"] == "Hello plan"
    });
    let home = run.dump()["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|p| {
            (p["tabs"].as_array().into_iter().flatten())
                .find(|t| t["key"] == s3)
                .map(|t| format!("tab:{}:{}", p["id"], t["id"]))
        })
        .unwrap_or_default();
    // `usePlan` parses at render: a panel built for a quiet session waits on no event.
    let switched = run.press(&home);
    run.draw();
    let d = run.dump();
    j.guard(
        "with the aside on Plan, the quiet session's plan is there a frame after the switch",
        peer && planned
            && switched
            && d["session"]["id"] == s3
            && d["shell"]["aside"]["view"] == "plan"
            && d["shell"]["aside"]["plan"]["title"] == "Hello plan",
        json!({
            "switched": switched,
            "view": d["shell"]["aside"]["view"],
            "title": d["shell"]["aside"]["plan"]["title"],
        }),
    );

    j.step("the panel's Show in chat scrolls the transcript to the plan's card");
    // The turn's long reply left the card above the viewport, and the transcript follows the tail.
    let d = run.dump();
    let following = d["session"]["following"] == json!(true);
    let card = d["session"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["kind"] == "plan")
        .and_then(|r| r["id"].as_str())
        .map(|id| format!("row:{id}"))
        .unwrap_or_default();
    let before = run.on_screen(&card);
    let shown = run.press("plan-show-in-chat");
    // The jump sets the offset from the column's measured children, which lands a frame later.
    let after = (0..6).any(|_| run.on_screen(&card));
    let let_go = run.dump()["session"]["following"] == json!(false);
    j.guard(
        "the plan's row was off screen while the transcript followed the tail, and the press \
         brings it into view and lets go",
        following && !before && shown && after && let_go,
        json!({
            "following": following,
            "onScreenBefore": before,
            "onScreenAfter": after,
            "letGo": let_go,
        }),
    );

    // Back to Changes, so the next session's own plan is what opens the aside on Plan.
    let reset = run.press("aside-view:changes");
    j.guard(
        "picking Changes leaves the inline plan's panel",
        reset && run.dump()["shell"]["aside"]["view"] == "changes",
        json!({ "view": run.dump()["shell"]["aside"]["view"] }),
    );

    j.step("an image pasted into the composer is saved and goes out with the next message");
    let pasted = run.paste_image();
    let (attached, dump) = run.wait(SETTLE, |d| {
        d["session"]["composer"]["attachments"]
            .as_array()
            .is_some_and(|a| a.len() == 1)
    });
    let attachment = &dump["session"]["composer"]["attachments"][0];
    let stored = attachment["path"].as_str().unwrap_or_default().to_string();
    j.guard(
        "the paste saves the clipboard's image through the server and attaches it",
        pasted
            && attached
            && attachment["kind"] == "image"
            && std::path::Path::new(&stored).exists(),
        json!({ "name": attachment["name"], "kind": attachment["kind"] }),
    );
    let before = exited.live.len();
    let sent = run.compose("E2E_IMAGE");
    // Waits on rest alone: the fold and the live view differ here (below).
    run.wait(SETTLE, |d| {
        at_rest(&d["session"])
            && d["session"]["kinds"]
                .as_array()
                .is_some_and(|k| k.len() > before + 1)
    });
    let (live, folded) = (run.items(), run.folded(&s3).items);
    let carried = live.iter().any(|it| {
        matches!(&it.kind, ItemKind::User { text, attachments, .. }
            if text == "E2E_IMAGE" && attachments.iter().any(|a| a.path == stored))
    });
    let logged = folded.iter().any(|it| {
        matches!(&it.kind, ItemKind::User { text, attachments, .. }
            if text == "E2E_IMAGE" && attachments.iter().any(|a| a.path == stored))
    });
    j.guard(
        "the message carries it, and the log records the stored file as its attachment",
        sent && carried && logged,
        json!({}),
    );

    j.step("a file and a screenshot dropped from Finder on the chat attach as a file and an image");
    let notes = sandbox.root.join("notes.txt");
    let shot = sandbox.root.join("screenshot.png");
    std::fs::write(&notes, "dropped\n").expect("write the dropped file");
    let pixel =
        hyprlayer_client::attachments::encode_png(1, 1, &[0, 0, 255, 255]).expect("encode a pixel");
    std::fs::write(&shot, pixel).expect("write the dropped image");
    let dropped = run.drop_files(vec![notes.clone(), shot.clone()]);
    let (attached, dump) = run.wait(SETTLE, |d| {
        d["session"]["composer"]["attachments"]
            .as_array()
            .is_some_and(|a| a.len() == 2)
    });
    let attachments = dump["session"]["composer"]["attachments"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let of = |kind: &str| attachments.iter().find(|a| a["kind"] == kind).cloned();
    let (file, image) = (of("file"), of("image"));
    let image_stored = image
        .as_ref()
        .and_then(|a| a["path"].as_str())
        .is_some_and(|p| std::path::Path::new(p).exists() && p != shot.display().to_string());
    j.guard(
        "the file attaches by its path and the PNG is copied in through the server",
        dropped
            && attached
            && file
                .as_ref()
                .is_some_and(|a| a["path"] == notes.display().to_string())
            && image_stored,
        json!({
            "names": attachments.iter().map(|a| a["name"].clone()).collect::<Vec<_>>(),
            "kinds": attachments.iter().map(|a| a["kind"].clone()).collect::<Vec<_>>(),
        }),
    );
    run.draw();
    let beside: Vec<bool> = (0..2)
        .map(|i| {
            let find = |id: String| run.cx.read(|cx| Tracker::find(cx, &id));
            let chip = find(format!("composer:attachment:{i}"));
            let remove = find(format!("composer:attachment:{i}:remove"));
            chip.zip(remove).is_some_and(|(chip, remove)| {
                let (c, r) = (chip.center(), remove.center());
                chip.contains(&r) && f32::from(r.x) > f32::from(c.x)
            })
        })
        .collect();
    j.guard(
        "each chip carries its own ×, at its right end",
        beside == [true, true],
        json!({ "beside": beside }),
    );
    let cleared = run.click("composer:attachment:1:remove")
        && run.click("composer:attachment:0:remove")
        && run
            .wait(SETTLE, |d| {
                d["session"]["composer"]["attachments"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
            })
            .0;
    j.guard("removing them empties the tray", cleared, json!({}));

    // ready card
    sandbox.restage_script(&claude, READY_STUB);
    let (ws, worktree) = run.workstream(&mut j, &project, "Ready work");
    let s4 = run.start(&mut j, &ws, Stage::Implement, "E2E_BUILD", None);
    run.worktrees.insert(s4.clone(), worktree);
    j.alias(&s4, "$SESSION_4");

    j.step("an implement turn that changed the worktree ends with the ready card");
    let (opened, _) = run.open(&s4);
    let built = run.settle(&s4, |s| at_rest(s) && !s["ready"].is_null());
    let card = &built.dump["session"]["ready"];
    run.draw();
    let shown = painted(&run.dump(), "ready");
    j.guard(
        "the card names the plan and the review's diff, after the turn that made it",
        opened
            && shown
            && card["title"] == "Ship hello"
            && card["files"] == 1
            && card["additions"] == 1
            && card["branch"].as_str().is_some_and(|b| !b.is_empty())
            && built.dump["session"]["readyBefore"].is_null(),
        json!({
            "title": card["title"],
            "files": card["files"],
            "additions": card["additions"],
            "deletions": card["deletions"],
            "notes": card["notes"],
            "base": card["base"],
        }),
    );
    compare(&mut j, "ready.built", &built);

    j.step("the card's Ship is ready once the PR lookup settles, and its Review changes opens the review");
    // `open` shows the page before the turn writes, so the panel's status trails the card.
    let (gated, dump) = run.wait(SETTLE, |d| {
        painted(d, "ready-ship")
            && d["shell"]["changes"]["ship"]["ready"] == true
            && d["shell"]["changes"]["unstaged"]
                .as_array()
                .is_some_and(|u| !u.is_empty())
    });
    let ship = dump["shell"]["changes"]["ship"].clone();
    let pressed = run.press("ready-review");
    let (reviewing, dump) = run.wait(SETTLE, |d| {
        d["shell"]["review"]["loaded"] == true && painted(d, "review-submit")
    });
    j.guard(
        "with work and no GitHub remote Ship is ready, and the review opens over the panes",
        gated && ship["ready"] == true && ship["livePr"] == false && pressed && reviewing,
        json!({ "ship": ship, "tabs": panes(&dump).into_iter().map(|(_, t, _)| t).collect::<Vec<_>>() }),
    );

    j.step("closing the review over a started session focuses that session's composer");
    let left = run.press("review-back");
    let (at_chat, _) = run.wait(SETTLE, |d| d["shell"]["review"].is_null());
    run.draw();
    run.type_focused("Z");
    let typed = run.dump()["session"]["composer"]["text"].clone();
    run.key("backspace");
    let cleared = run.dump()["session"]["composer"]["text"].clone();
    j.guard(
        "a character typed after ‹ Chat reaches the started session's composer, not the page",
        left && at_chat && typed == "Z" && cleared == "",
        json!({ "typed": typed, "cleared": cleared }),
    );

    // the aside's Plan/Changes switcher
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let plan = shared.join("plans").join("aside.md");
    std::fs::create_dir_all(plan.parent().expect("a plans dir")).expect("create the plans dir");
    std::fs::write(&plan, PLAN).expect("write the plan");
    let (ws, worktree) = run.workstream(&mut j, &project, "Plan aside");
    // Attached, as a composer's plan chip sends it: the prompt's "Relevant documents" names it.
    let s_aside = io.handle().block_on(async {
        let (session, _prompt, _stream, events) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::Implement,
                "E2E_PLAN".into(),
                vec![plan.display().to_string()],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start_stage_session");
        j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("launch_and_converse");
        drop(events);
        session.id
    });
    run.worktrees.insert(s_aside.clone(), worktree);
    j.alias(&s_aside, "$SESSION_ASIDE");

    j.step(
        "an implementing session's plan opens the aside on it, and a picked segment then sticks",
    );
    let (opened, _) = run.open(&s_aside);
    run.settle(&s_aside, at_rest);
    run.draw();
    // `usePlanAside`'s auto-open: the implement stage's plan takes the aside without a click.
    let (auto, dump) = run.wait(SETTLE, |d| d["shell"]["aside"]["view"] == "plan");
    let aside = dump["shell"]["aside"].clone();
    // Picking Changes back records the choice, and leaves the later steps the view they expect.
    let picked = run.press("aside-view:changes");
    let (switched, chosen) = run.wait(SETTLE, |d| d["shell"]["aside"]["view"] == "changes");
    run.draw();
    let stuck = run.dump()["shell"]["aside"]["view"] == "changes";
    j.guard(
        "the aside opens on the plan, reads its phases, and stays on Changes once that is picked",
        opened
            && auto
            && aside["segments"] == json!(["plan", "changes"])
            && aside["plan"]["file"] == "aside.md"
            && aside["plan"]["phases"].as_array().map(Vec::len) == Some(4)
            && picked
            && switched
            && stuck,
        json!({
            "segments": aside["segments"],
            "autoOpened": aside["view"],
            "file": aside["plan"]["file"],
            "status": aside["plan"]["status"],
            "progressLabel": aside["plan"]["progressLabel"],
            "picked": chosen["shell"]["aside"]["view"],
        }),
    );

    j.step(
        "switching back to a session with a doc plan shows that plan in the switch's first frame",
    );
    // Another implementing session in the workstream takes the aside onto its own plan.
    let other_plan = shared.join("plans").join("other.md");
    std::fs::write(
        &other_plan,
        "# Other plan\n\n## Phase 1: Only\n\n- [ ] Do it\n",
    )
    .expect("write the other plan");
    let s_other = io.handle().block_on(async {
        let (session, _prompt, _stream, events) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::Implement,
                "E2E_PLAN".into(),
                vec![other_plan.display().to_string()],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start_stage_session");
        j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("launch_and_converse");
        drop(events);
        session.id
    });
    j.alias(&s_other, "$SESSION_ASIDE_PEER");
    let (peer, _) = run.open(&s_other);
    run.settle(&s_other, at_rest);
    let (on_other, _) = run.wait(SETTLE, |d| {
        d["shell"]["aside"]["view"] == "plan" && d["shell"]["aside"]["plan"]["file"] == "other.md"
    });
    let home = run.dump()["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|p| {
            (p["tabs"].as_array().into_iter().flatten())
                .find(|t| t["key"] == s_aside)
                .map(|t| format!("tab:{}:{}", p["id"], t["id"]))
        })
        .unwrap_or_default();
    // Held replies keep the doc's read in flight, so the frame shows only what the panel held.
    proxy.stalled.store(true, Ordering::Relaxed);
    let switched = run.press(&home);
    run.draw();
    let d = run.dump();
    proxy.stalled.store(false, Ordering::Relaxed);
    let panel = d["shell"]["aside"]["plan"].clone();
    j.guard(
        "the panel reads the doc's phases on the first frame after the switch",
        peer && on_other
            && switched
            && d["session"]["id"] == s_aside
            && panel["file"] == "aside.md"
            && panel["phases"].as_array().map(Vec::len) == Some(4),
        json!({
            "switched": switched,
            "file": panel["file"],
            "phases": panel["phases"].as_array().map(Vec::len),
        }),
    );
    // Back on Changes, as the steps below expect.
    run.press("aside-view:changes");
    run.wait(SETTLE, |d| d["shell"]["aside"]["view"] == "changes");

    // mid_turn_messages
    sandbox.restage_script(&claude, claude_stubs::MID_TURN);
    let (ws, worktree) = run.workstream(&mut j, &project, "Steer work");
    let s5 = run.start(&mut j, &ws, Stage::General, "E2E_HELLO", None);
    run.worktrees.insert(s5.clone(), worktree);
    j.alias(&s5, "$SESSION_5");

    j.step("Enter hands a message to the desktop's running turn");
    let (opened, _) = run.open(&s5);
    run.settle(&s5, at_rest);
    let sent = run.compose("E2E_STEER run the slow tool");
    // The stub's tool holds the turn open until the next line arrives.
    let (running, held) = run.wait(SETTLE, |d| {
        d["session"]["streaming"] == true
            && d["session"]["kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "tool"))
    });
    // `SessionTabDot` carries no `animate-work-pulse`; only `PtyTabDot` pulses.
    let dot = active_dot(&held);
    j.guard(
        "mid-turn the session tab's dot reads working and holds still",
        dot == json!({ "tone": "working", "pulse": false }),
        json!({ "dot": dot }),
    );
    let dump = run.dump_after_enter("E2E_MIDTURN also mention lemons", false);
    let chip = &dump["session"]["queued"];
    let id = chip[0]["clientMessageId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&id, "$STEERED");
    j.guard(
        "it goes out at once, a chip with its message id until the harness takes it in",
        opened
            && sent
            && running
            && !id.is_empty()
            && chip
                .as_array()
                .is_some_and(|q| q.len() == 1 && q[0]["text"] == "E2E_MIDTURN also mention lemons")
            && dump["session"]["composer"]["text"] == "",
        json!({ "queued": chip.as_array().map(Vec::len) }),
    );
    let steered = run.settle(&s5, at_rest);
    let stored: Vec<Option<String>> = run
        .log(&s5)
        .into_iter()
        .filter_map(|row| match row.event {
            SessionEvent::UserMessage {
                text,
                client_message_id,
                ..
            } if text.starts_with("E2E_MIDTURN") => Some(client_message_id),
            _ => None,
        })
        .collect();
    let harness_log = std::fs::read_to_string(sandbox.root.join("harness.log")).unwrap_or_default();
    let taken = harness_log.matches("E2E_MIDTURN").count();
    j.guard(
        "the harness takes it in once, and the log holds it once, under the chip's id",
        taken == 1 && stored == [Some(id.clone())],
        json!({ "taken": taken, "stored": stored }),
    );
    let order: Vec<&str> = steered
        .live
        .iter()
        .filter_map(|it| match &it.kind {
            ItemKind::Tool {
                result: Some(_), ..
            } => Some("toolResult"),
            ItemKind::User {
                client_message_id: Some(c),
                ..
            } if *c == id => Some("steered"),
            ItemKind::Assistant { text, .. } if text == "E2E_HEARD_STEER" => Some("heard"),
            _ => None,
        })
        .collect();
    j.guard(
        "the chip settles into its echo, after the running tool's result and before the reply that heard it",
        order == ["toolResult", "steered", "heard"],
        json!({ "order": order }),
    );
    compare(&mut j, "steer.rest", &steered);

    j.step("cmd/ctrl-Enter during a command cuts the turn and is answered next");
    run.compose("E2E_LONG run the slow command");
    run.wait(SETTLE, |d| {
        d["session"]["streaming"] == true && last_kind(d) == "tool"
    });
    let instead = "E2E_NOW do this instead";
    run.dump_after_enter(instead, true);
    let cut = run.settle(&s5, at_rest);
    let after = answers(&cut.live, instead);
    j.guard(
        "the reply comes right after the message, and no row says the turn was interrupted",
        after == [instead, "E2E_HEARD_NOW"]
            && cut.sent_now_cuts() == 1
            && cut.interrupted_rows() == 0,
        json!({ "after": after, "sentNowCuts": cut.sent_now_cuts(), "interruptedRows": cut.interrupted_rows() }),
    );
    compare(&mut j, "now.rest", &cut);

    j.step("Enter waits behind an open ask, and cmd/ctrl-Enter then sends it past the ask");
    run.compose("E2E_ASKS for leave to run it");
    let (asked, waiting) = run.wait(SETTLE, |d| {
        !d["session"]["pendingPermission"].is_null()
            && sidebar_line(d, &ws).as_deref() == Some("Wants to run sleep 8")
    });
    let ask_group = waiting["session"]["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .rev()
                .find(|row| row["kind"] == "group")
                .and_then(|row| row["text"].as_str())
        })
        .unwrap_or_default()
        .to_string();
    let past = "E2E_NOW never mind the ask";
    let held = run.dump_after_enter(past, false)["session"].clone();
    run.wait(Duration::from_millis(500), |_| false);
    let log = std::fs::read_to_string(sandbox.root.join("harness.log")).unwrap_or_default();
    let elsewhere = run.open_asks_elsewhere(&s5);
    let still_asks = !run.dump()["session"]["pendingPermission"].is_null();
    j.guard(
        "it waits here while the ask is open, the pending shell group reads running, and the harness is not sent it",
        asked
            && still_asks
            && ask_group.starts_with("Running 1 shell command…")
            && elsewhere == Some(1)
            && held["queued"][0]["text"] == past
            && held["queued"][0]["clientMessageId"].is_null()
            && !log.contains(past),
        json!({
            "sidebar": sidebar_line(&waiting, &ws),
            "askGroup": ask_group,
            "queued": held["queued"].as_array().map(Vec::len),
            "stillAsks": still_asks,
            "openAsksElsewhere": elsewhere,
        }),
    );
    run.dump_after_enter("", true);
    let cut = run.settle(&s5, at_rest);
    let (cleared, dump) = run.wait(SETTLE, |d| {
        sidebar_line(d, &ws).is_none_or(|line| !line.starts_with("Wants"))
    });
    let after = answers(&cut.live, past);
    let elsewhere = run.open_asks_elsewhere(&s5);
    let denied_rows = cut
        .painted
        .iter()
        .flatten()
        .filter(|row| row.kind() == "permission")
        .count();
    j.guard(
        "the message is answered once, the withdrawn ask does not read denied, and it is gone everywhere",
        after == [past, "E2E_HEARD_NOW"] && cleared && elsewhere == Some(0) && denied_rows == 0,
        json!({
            "after": after,
            "sidebar": sidebar_line(&dump, &ws),
            "openAsksElsewhere": elsewhere,
            "deniedRows": denied_rows,
            "interruptedRows": cut.interrupted_rows(),
        }),
    );
    compare(&mut j, "ask.cut", &cut);

    j.step("stopping a turn with a message queued answers that message next");
    run.compose("E2E_WRITES a long answer");
    run.wait(SETTLE, |d| {
        d["session"]["streaming"] == true && last_kind(d) == "assistant"
    });
    let queued = "E2E_QUEUED and this";
    run.dump_after_enter(queued, false);
    run.act(|m, cx| m.interrupt(cx));
    let stopped = run.settle(&s5, at_rest);
    let after = answers(&stopped.live, queued);
    j.guard(
        "it is answered once, and no row says the turn was interrupted",
        after == [queued, "E2E_HEARD_WAITING"] && stopped.interrupted_rows() == 0,
        json!({ "after": after, "interruptedRows": stopped.interrupted_rows() }),
    );
    compare(&mut j, "queued.stop", &stopped);

    j.step("a dropped link resyncs the session from its cursor, with the turns another device sent meanwhile");
    let connects = run.dump()["connects"].as_u64().unwrap_or(0);
    proxy.cut(true);
    let (lost, dump) = run.wait(SETTLE, |d| {
        d["connection"]["state"] == "lost" && d["session"]["link"] == "detached"
    });
    j.guard(
        "the cut loses the server, and the session's stream with it",
        lost,
        json!({ "connection": dump["connection"]["state"], "link": dump["session"]["link"] }),
    );
    let away = ["E2E_AWAY_ONE", "E2E_AWAY_TWO"];
    for text in away {
        io.handle()
            .block_on(run.oracle.send_user_message(
                s5.clone(),
                text.into(),
                vec![],
                None,
                None,
                None,
            ))
            .expect("the oracle sends");
        let deadline = Instant::now() + SETTLE;
        while !turn_ended(&run.log(&s5), text) && Instant::now() < deadline {
            run.wait(Duration::from_millis(100), |_| false);
        }
    }
    let log = run.log(&s5);
    j.guard(
        "another device's turns end while the desktop is away",
        away.iter().all(|text| turn_ended(&log, text))
            && run.dump()["connection"]["state"] == "lost",
        json!({}),
    );
    proxy.cut(false);
    let (back, dump) = run.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected" && d["session"]["link"] == "attached"
    });
    j.guard(
        "it reconnects on its own and reattaches the session",
        back && dump["connects"].as_u64().is_some_and(|n| n > connects),
        json!({ "connection": dump["connection"]["state"], "link": dump["session"]["link"] }),
    );
    let resynced = run.settle(&s5, at_rest);
    let users = user_texts(&resynced.live);
    j.guard(
        "those turns show without a pull, each once and in order",
        users.ends_with(&away.map(String::from))
            && away
                .iter()
                .all(|text| users.iter().filter(|u| u == text).count() == 1),
        json!({ "users": users }),
    );
    let last = run.log(&s5).last().map(|row| row.seq);
    j.guard(
        "its cursor reaches the log's last row: no seq skipped or applied twice",
        last.is_some() && resynced.dump["session"]["appliedSeq"].as_i64() == last,
        json!({}),
    );
    compare(&mut j, "reconnect.resync", &resynced);

    j.step("after a switch to another tab and back, with no click, the composer takes typing and session.stop's chord ends a running turn");
    let away = run.chord("tab.new") && run.dump()["session"].is_null();
    let mut back = false;
    for _ in 0..4 {
        if run.chord("tab.next") && run.dump()["session"]["id"] == s5.as_str() {
            back = true;
            break;
        }
    }
    run.input("E2E_STOP hold the tool");
    let typed = run.dump()["session"]["composer"]["text"] == "E2E_STOP hold the tool";
    let sent = run.key("enter");
    let (running, _) = run.wait(SETTLE, |d| {
        d["session"]["streaming"] == true
            && d["session"]["kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k == "tool"))
    });
    let handled = run.chord("session.stop");
    run.settle(&s5, at_rest);
    run.act(|m, cx| m.stop_due(cx));
    let stopped = run.settle(&s5, at_rest);
    j.guard(
        "the shown tab's composer takes typing and Enter, and the chord stops the turn without a kill",
        away && back
            && typed
            && sent
            && running
            && handled
            && turn_ended(&run.log(&s5), "E2E_STOP hold the tool")
            && stopped.dump["session"]["live"] == true,
        json!({ "back": back, "typed": typed, "handled": handled, "state": stopped.dump["session"]["state"] }),
    );
    compare(&mut j, "tab.stop", &stopped);

    j.step("after the route leaves the tab and nav.back returns, with no click, session.stop's chord lands");
    let left = run.chord("nav.dashboard") && run.dump()["shell"]["route"]["page"] == "home";
    let back = run.chord("nav.back");
    let shown = run.dump()["session"]["id"] == s5.as_str();
    let tools = |d: &Value| {
        d["session"]["kinds"]
            .as_array()
            .map_or(0, |k| k.iter().filter(|k| *k == "tool").count())
    };
    let before = tools(&run.dump());
    run.input("E2E_STOP again");
    let sent = run.key("enter");
    let (running, _) = run.wait(SETTLE, |d| {
        d["session"]["streaming"] == true && tools(d) == before + 1
    });
    let handled = run.chord("session.stop");
    run.settle(&s5, at_rest);
    run.act(|m, cx| m.stop_due(cx));
    let refocused = run.settle(&s5, at_rest);
    j.guard(
        "nav.back's chord is handled after the tab was hidden, and the shown tab's composer takes Enter and session.stop",
        left && back
            && shown
            && sent
            && running
            && handled
            && turn_ended(&run.log(&s5), "E2E_STOP again"),
        json!({ "back": back, "handled": handled }),
    );
    compare(&mut j, "tab.refocus", &refocused);

    j.step("tab.close's chord ends a composer session on the server");
    let closed = run.chord("tab.close") && run.dump()["session"].is_null();
    let ended = run.ended(&ws, &s5, false);
    j.guard(
        "the server no longer runs it, and its row is not archived",
        closed && ended,
        json!({ "closed": closed, "ended": ended }),
    );
    compare(&mut j, "tab.closed", &refocused);

    j.step("tab.archive's chord on a working session asks first, then ends and archives it");
    let s7 = run.start(&mut j, &ws, Stage::General, "E2E_HELLO", None);
    j.alias(&s7, "$SESSION_7");
    let worktree = run.worktrees[&s5].clone();
    run.worktrees.insert(s7.clone(), worktree);
    let (opened, _) = run.open(&s7);
    let rested = run.settle(&s7, at_rest);
    run.input("E2E_STOP hold the tool");
    let sent = run.key("enter");
    let (running, _) = run.wait(SETTLE, |d| d["session"]["streaming"] == true);
    let asked = run.chord("tab.archive") && run.dump()["session"]["id"] == s7.as_str();
    let confirmed = run.press("stop-archive-confirm") && run.dump()["session"].is_null();
    let ended = run.ended(&ws, &s7, true);
    j.guard(
        "the confirm keeps the tab until Stop and archive, and the server ends and archives the session",
        opened && sent && running && asked && confirmed && ended,
        json!({ "asked": asked, "confirmed": confirmed, "ended": ended }),
    );
    compare(&mut j, "tab.archived", &rested);

    // auth_required
    sandbox.restage_script(&claude, claude_stubs::AUTH_REQUIRED);
    // Signed in with a revoked key: the sign-in check can't see the fix, so a turn or Retry must.
    let (signed_in, revoked) = (sandbox.root.join("signed-in"), sandbox.root.join("revoked"));
    std::fs::write(&signed_in, "").expect("sign in");
    std::fs::write(&revoked, "").expect("revoke the key");
    let (ws, worktree) = run.workstream(&mut j, &project, "Auth work");
    let s6 = run.start(&mut j, &ws, Stage::General, "E2E_SIGNED_OUT", None);
    run.worktrees.insert(s6.clone(), worktree);
    j.alias(&s6, "$SESSION_6");

    j.step("an expired login's reply shows the sign-in card");
    let (opened, _) = run.open(&s6);
    let flagged = run.settle(&s6, at_rest);
    let first = auth_cards(&mut run);
    let settings_first = first.first().is_some_and(|id| {
        let [settings, retry] = ["settings", "retry"].map(|button| {
            (run.cx
                .read(|cx| Tracker::find(cx, &format!("auth:{id}:{button}"))))
            .map(|b| b.left())
        });
        settings
            .zip(retry)
            .is_some_and(|(settings, retry)| settings < retry)
    });
    j.guard(
        "the flagged reply, and only it, carries the card with its Retry",
        opened
            && settings_first
            && first.len() == 1
            && Some(&first[0]) == flagged_ids(&flagged.live).last(),
        json!({ "cards": first.len(), "flagged": flagged_ids(&flagged.live).len() }),
    );
    compare(&mut j, "auth.flagged", &flagged);

    j.step("a login made outside the card clears it once another device's turn gets through");
    std::fs::remove_file(&revoked).expect("restore the key");
    io.handle()
        .block_on(run.oracle.send_user_message(
            s6.clone(),
            "E2E_AFTER_LOGIN".into(),
            vec![],
            None,
            None,
            None,
        ))
        .expect("the oracle sends");
    let deadline = Instant::now() + SETTLE;
    while !turn_ended(&run.log(&s6), "E2E_AFTER_LOGIN") && Instant::now() < deadline {
        run.wait(Duration::from_millis(100), |_| false);
    }
    run.wait(SETTLE, |d| d["session"]["phase"] == "behind");
    run.act(|m, cx| m.pull_now(cx));
    let cleared = run.settle(&s6, at_rest);
    let gone = auth_cards(&mut run);
    j.guard(
        "the card is gone, the old reply keeps its flag, and the new turn's reply is unflagged",
        gone.is_empty()
            && flagged_ids(&cleared.live) == flagged_ids(&flagged.live)
            && last_reply(&cleared.live)
                .is_some_and(|(text, auth)| text.starts_with("E2E_REPLY") && !auth),
        json!({ "cards": gone.len(), "last": last_reply(&cleared.live) }),
    );
    compare(&mut j, "auth.cleared", &cleared);

    j.step("the card's Retry relaunches the harness and sends the stopped message again");
    std::fs::write(&revoked, "").expect("revoke the key");
    let sent = run.compose("E2E_SIGNED_OUT_AGAIN");
    let reflagged = run.settle(&s6, |s| {
        at_rest(s)
            && s["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["auth"] == true))
    });
    let card = auth_cards(&mut run);
    j.guard(
        "the next signed-out turn opens a new card",
        sent && card.len() == 1 && Some(&card[0]) == flagged_ids(&reflagged.live).last(),
        json!({ "cards": card.len() }),
    );
    std::fs::remove_file(&revoked).expect("restore the key");
    let spawns = || {
        std::fs::read_to_string(sandbox.root.join("spawns.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("resume "))
            .count()
    };
    let resumes = spawns();
    let retried = card
        .first()
        .is_some_and(|id| run.press(&format!("auth:{id}:retry")));
    let retry = run.settle(&s6, |s| {
        at_rest(s)
            && s["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|r| r["auth"].is_null()))
    });
    let resent = run
        .log(&s6)
        .iter()
        .filter(|row| {
            matches!(&row.event, SessionEvent::UserMessage { text, .. } if text == "E2E_SIGNED_OUT_AGAIN")
        })
        .count();
    j.guard(
        "it relaunches the harness on its session, resends the message once, and the card clears",
        retried
            && spawns() == resumes + 1
            && resent == 2
            && auth_cards(&mut run).is_empty()
            && last_reply(&retry.live).is_some_and(|(text, auth)| text.starts_with("E2E_REPLY") && !auth),
        json!({ "retried": retried, "relaunches": spawns() - resumes, "resent": resent, "last": last_reply(&retry.live) }),
    );
    compare(&mut j, "auth.retried", &retry);

    j.step("a sign-in made elsewhere, with no turn and no Retry, retries once on its own");
    std::fs::remove_file(&signed_in).expect("sign out");
    let card = signed_out_card(&mut run, &s6, "E2E_SIGNED_OUT_THIRD");
    let resumes = spawns();
    std::fs::write(&signed_in, "").expect("sign in");
    let healed = run.settle(&s6, |s| {
        at_rest(s)
            && s["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|r| r["auth"].is_null()))
    });
    // Past one more poll, so a second retry would have shown.
    run.wait(Duration::from_secs(6), |_| false);
    let resent = sent_count(&run.log(&s6), "E2E_SIGNED_OUT_THIRD");
    j.guard(
        "the poll sees the login, relaunches once and resends; the card clears",
        card.is_some()
            && spawns() == resumes + 1
            && resent == 2
            && auth_cards(&mut run).is_empty()
            && last_reply(&healed.live).is_some_and(|(text, auth)| text.starts_with("E2E_REPLY") && !auth),
        json!({ "card": card.is_some(), "relaunches": spawns() - resumes, "resent": resent, "last": last_reply(&healed.live) }),
    );
    compare(&mut j, "auth.healed", &healed);

    j.step("a sign-in whose retry fails again retries no more");
    std::fs::remove_file(&signed_in).expect("sign out");
    let card = signed_out_card(&mut run, &s6, "E2E_SIGNED_OUT_FOURTH");
    let resumes = spawns();
    std::fs::write(&revoked, "").expect("revoke the key");
    std::fs::write(&signed_in, "").expect("sign in");
    let (again, _) = run.wait(SETTLE, |d| {
        d["session"]["authSeen"] == json!(["claude"])
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.last()
                    .is_some_and(|r| r["auth"] == true && r["id"].as_str() != card.as_deref())
            })
    });
    run.wait(Duration::from_secs(12), |_| false);
    let still = auth_cards(&mut run);
    j.guard(
        "it relaunches once, the new card starts from the login it saw, and two polls later nothing more ran",
        card.is_some() && again && spawns() == resumes + 1 && still.len() == 1,
        json!({ "relaunches": spawns() - resumes, "cards": still.len() }),
    );
    let looped = run.settle(&s6, at_rest);
    compare(&mut j, "auth.no_loop", &looped);

    // session extras
    sandbox.restage_script(&claude, EXTRAS_STUB);
    io.handle().block_on(update_settings(&mut j, &client, |s| {
        s.prompts.custom.push(CustomPrompt {
            id: "e2e-review".into(),
            name: "Review diff".into(),
            body: "Review the diff for {{input:focus}}".into(),
            overrides: Default::default(),
            chord: None,
            pinned: true,
        });
        // Its slug is the first prompt's, so `/review-diff` would run that one instead.
        s.prompts.custom.push(CustomPrompt {
            id: "e2e-review-again".into(),
            name: "Review diff".into(),
            body: "E2E_CHIP_DIRECT run the checks".into(),
            overrides: Default::default(),
            chord: None,
            pinned: true,
        });
    }));
    let (ws, worktree) = run.workstream(&mut j, &project, "Extras");
    let s8 = run.start(&mut j, &ws, Stage::General, "E2E_EXTRAS_FIRST", None);
    run.worktrees.insert(s8.clone(), worktree.clone());
    j.alias(&s8, "$SESSION_8");

    j.step("a pinned prompt sits above the composer, and a click fills in its command");
    let (opened, _) = run.open(&s8);
    run.settle(&s8, at_rest);
    let (chipped, dump) = run.wait(SETTLE, |d| painted(d, "prompt-chip:0"));
    let pressed = run.press("prompt-chip:0");
    let (filled, _) = run.wait(SETTLE, |d| {
        d["session"]["composer"]["text"] == "/review-diff "
    });
    j.guard(
        "the chip names the pinned prompt, and its click puts the command in the composer",
        opened && chipped && pressed && filled,
        json!({ "chips": dump["extras"]["chips"], "filled": filled }),
    );
    let all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    run.key(all);
    run.key("backspace");

    j.step(
        "a pinned prompt whose command another prompt holds runs its own body, and the draft stays",
    );
    let drafted = run.type_text("E2E_DRAFT_KEPT");
    let pressed = run.press("prompt-chip:1");
    let ran = run.settle(&s8, |s| {
        at_rest(s)
            && s["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("E2E_CHIP_DIRECT"))
                })
            })
    });
    let sent = user_texts(&ran.live);
    let draft = ran.dump["session"]["composer"]["text"].clone();
    j.guard(
        "the chip sends its prompt to the session, as pickPrompt's runCustomPrompt does, and leaves the draft",
        drafted
            && pressed
            && sent.last().map(String::as_str) == Some("E2E_CHIP_DIRECT run the checks")
            && draft == "E2E_DRAFT_KEPT",
        json!({ "sent": sent.last(), "draft": draft }),
    );
    run.press("composer:input");
    run.key(all);
    run.key("backspace");
    let typed = run.compose("/review-diff the parser");
    let resolved = run.settle(&s8, |s| {
        at_rest(s)
            && s["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("Review diff"))
                }) && rows.len() > 4
            })
    });
    let sent = user_texts(&resolved.live);
    j.guard(
        "a typed /command runs its prompt with the argument filled in",
        typed && sent.last().map(String::as_str) == Some("Review the diff for the parser"),
        json!({ "sent": sent.last() }),
    );

    j.step("the sessions button lists the workstream's sessions; Archive, ⌘⇧A and Restore round-trip one");
    let s9 = run.start(&mut j, &ws, Stage::General, "E2E_EXTRAS_OTHER", None);
    run.worktrees.insert(s9.clone(), worktree);
    j.alias(&s9, "$SESSION_9");
    let other = format!("sessions:{s9}");
    run.draw();
    if !painted(&run.dump(), "sessions-popover") {
        run.press("status-sessions");
    }
    let (listed, dump) = run.wait(SETTLE, |d| {
        painted(d, &other)
            && painted(d, &format!("sessions:{s8}"))
            && d["extras"]["sessions"]["current"]
                .as_array()
                .is_some_and(|rows| {
                    rows.iter()
                        .any(|r| r["key"] == s9.as_str() && r["archivable"] == true)
                })
    });
    let current = dump["extras"]["sessions"]["current"].clone();
    // `onRowKey`: Down from the filter takes the rows, Up from the first gives the filter back.
    let keys: Vec<Value> = current
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["key"].clone())
        .collect();
    run.press("sessions-filter");
    let mut walk = vec![run.dump()["extras"]["sessions"]["cursor"].clone()];
    for key in ["down", "down", "up", "up", "down", "end", "home"] {
        run.key(key);
        walk.push(run.dump()["extras"]["sessions"]["cursor"].clone());
    }
    let (first, second, last) = (
        keys.first().cloned().unwrap_or_default(),
        keys.get(1).cloned().unwrap_or_default(),
        keys.last().cloned().unwrap_or_default(),
    );
    j.guard(
        "the rows take the arrow keys from the filter and give them back from the top",
        keys.len() >= 2
            && walk
                == [
                    Value::Null,
                    first.clone(),
                    second,
                    first.clone(),
                    Value::Null,
                    first.clone(),
                    last,
                    first,
                ],
        json!({ "walk": walk.iter().map(|k| keys.iter().position(|r| r == k)).collect::<Vec<_>>() }),
    );
    // `onSearchKey` focuses the row last walked to, so back in the filter Down returns to it.
    run.key("down");
    let walked = run.dump()["extras"]["sessions"]["cursor"].clone();
    run.press("sessions-filter");
    run.key("down");
    let back = run.dump()["extras"]["sessions"]["cursor"].clone();
    j.guard(
        "Down from the filter, clicked back into, returns to the row last walked to",
        keys.len() >= 2 && walked == keys[1] && back == walked,
        json!({ "back": keys.iter().position(|r| *r == back) }),
    );
    let archive = format!("sessions-archive:{s9}");
    let archived = run.press(&archive)
        && run.wait(SETTLE, |d| !painted(d, &other)).0
        && run.row(&ws, &s9) == Some(true);
    j.guard(
        "the current list holds both, the open one marked, and Archive archives the other",
        listed && archived,
        json!({ "current": current, "archived": archived }),
    );
    let restore = format!("archived-restore:session:{s9}");
    let toggled = run.chord("view.toggleArchivedAgents");
    let (shown, dump) = run.wait(SETTLE, |d| {
        d["extras"]["sessions"]["view"] == "archived" && painted(d, &restore)
    });
    let rows = dump["extras"]["sessions"]["archived"].clone();
    let restored = run.press(&restore);
    let (reopened, _) = run.wait(SETTLE, |d| {
        d["session"]["id"] == s9.as_str() && !painted(d, "sessions-popover")
    });
    j.guard(
        "⌘⇧A opens the archive, and Restore unarchives the session and opens its tab",
        toggled && shown && restored && reopened && run.row(&ws, &s9) == Some(false),
        json!({ "archived": rows, "reopened": reopened }),
    );

    j.step("another device's running turn reads as that device working");
    sandbox.restage_script(&claude, claude_stubs::MID_TURN);
    let s10 = run.start(&mut j, &ws, Stage::General, "E2E_HERE_FIRST", None);
    j.alias(&s10, "$SESSION_10");
    let (opened, _) = run.open(&s10);
    let (rested, _) = run.wait(SETTLE, |d| {
        d["session"]["id"] == s10.as_str()
            && d["session"]["composer"]["activity"]["label"] != "Connecting to Claude…"
            && d["session"]["streaming"] == false
    });
    let oracle = run.oracle.clone();
    let send = |text: &str| {
        io.handle()
            .block_on(oracle.send_user_message(s10.clone(), text.into(), vec![], None, None, None))
            .is_ok()
    };
    // The stub's tool holds the oracle's turn open until its next line.
    let held = send("E2E_STEER from the oracle");
    let label = |d: &Value| d["session"]["composer"]["activity"]["label"].clone();
    let (working, dump) = run.wait(SETTLE, |d| label(d) == "oracle is working…");
    let released = send("E2E_RELEASE");
    j.guard(
        "the composer's status names the oracle as working while its turn runs",
        opened && rested && held && working && released,
        json!({ "label": label(&dump) }),
    );

    j.step("an implement session's inline plan carries its lifecycle steps");
    sandbox.restage_script(&claude, claude_stubs::PLAN_MODE);
    let (ws, _) = run.workstream(&mut j, &project, "Inline build");
    let s11 = run.start(&mut j, &ws, Stage::Implement, "PRESENT_PLAN now", None);
    j.alias(&s11, "$SESSION_11");
    let (shown, _) = run.open(&s11);
    run.settle(&s11, at_rest);
    let (mounted, d) = run.wait(SETTLE, |d| {
        d["shell"]["aside"]["plan"]["lifecycle"]["implement"] == s11.as_str()
    });
    let panel = &d["shell"]["aside"]["plan"];
    j.guard(
        "the inline Plan panel's steps attach to the session that presented it",
        shown && mounted,
        json!({ "title": panel["title"], "stage": panel["lifecycle"]["stage"], "badge": panel["badge"] }),
    );

    j.step("a reply that opens before its reasoning closes streams on below it, as the log has it");
    let (ws, worktree) = run.workstream(&mut j, &project, "Interleaved parts");
    let s12 = run.start_on(
        &mut j,
        &ws,
        Stage::General,
        "E2E_PLAIN",
        None,
        (Harness::Opencode, Some("opencode/stub-free")),
    );
    run.worktrees.insert(s12.clone(), worktree);
    j.alias(&s12, "$SESSION_12");
    let (opened, _) = run.open(&s12);
    let (answered, _) = run.wait(SETTLE, |d| at_rest(&d["session"]));
    let stub = sandbox.app_data.join("opencode/opencode-stub");
    std::fs::create_dir_all(&stub).expect("the OpenCode stub's dir");
    std::fs::write(
        stub.join("control.json"),
        json!({ "interleaved": true, "child": true }).to_string(),
    )
    .expect("write the OpenCode stub's control");
    run.act(|m, cx| {
        m.send_message("E2E_INTERLEAVED".into(), vec![], None, cx);
    });
    let plain = "model=stub-free earlier=[]";
    let (half, whole) = ("Reading the README.", "Reading the README. It says demo.");
    let half_way = [(plain, false), (half, false), (half, true)];
    let (streamed, _) = run.until(|items| replies_and_streaming(items) == half_way);
    let before = run.items();
    j.guard(
        "the reply shows while its reasoning is still open",
        opened && answered && streamed && kinds(&before).last() == Some(&"assistant"),
        json!({ "kinds": kinds(&before), "replies": replies_and_streaming(&before) }),
    );
    std::fs::write(stub.join("reply-release"), "").expect("let the reply go on");
    let (asked, dump) = run.wait(SETTLE, |d| !d["session"]["pendingPermission"].is_null());
    let during = run.items();
    j.guard(
        "its thinking and a subagent's ask land above it, and it stays the same open row",
        asked
            && kinds(&during).ends_with(&["thinking", "permission", "assistant"])
            && replies_and_streaming(&during) == half_way
            && during.last().map(|it| &it.id) == before.last().map(|it| &it.id),
        json!({ "kinds": kinds(&during), "replies": replies_and_streaming(&during) }),
    );
    let request = text(&dump, "/session/pendingPermission/requestId");
    let allowed = run.press(&format!("permission:{request}:allow"));
    let (rested, _) = run.wait(SETTLE, |d| at_rest(&d["session"]));
    run.draw();
    let folded = run.folded(&s12);
    let live = run.items();
    j.guard(
        "the finished turn has each reply once and whole, item for item what the log folds to",
        allowed
            && rested
            && replies_and_streaming(&live) == [(plain, false), (half, false), (whole, false)]
            && without_ids_and_origin(json!(live)) == without_ids_and_origin(json!(folded.items)),
        json!({ "live": kinds(&live), "log": kinds(&folded.items), "replies": replies_and_streaming(&live) }),
    );
    let expected = run.expected(&s12, &folded, Harness::Opencode);
    let shown = run.painted().unwrap_or_default();
    j.guard(
        "its transcript paints the rows a reopened tab does",
        without_ids_and_origin(json!(shown)) == without_ids_and_origin(json!(expected)),
        json!({ "painted": shown.iter().map(Row::kind).collect::<Vec<_>>(), "reopened": expected.iter().map(Row::kind).collect::<Vec<_>>() }),
    );
    j.guard(
        "the text announcing a tool is logged ahead of its call, as OpenCode stores it",
        kinds(&folded.items)[3..6] == ["thinking", "assistant", "tool"],
        json!({ "log": kinds(&folded.items) }),
    );

    j.step("a turn that dies at a tool call, its text never closed, keeps the text and the call");
    std::fs::write(
        stub.join("control.json"),
        json!({ "interleaved": true, "unclosed": true }).to_string(),
    )
    .expect("write the OpenCode stub's control");
    run.act(|m, cx| {
        m.send_message("E2E_UNCLOSED".into(), vec![], None, cx);
    });
    let (failed, _) = run.until(|items| replies_and_streaming(items).len() == 5);
    let (rested, _) = run.wait(SETTLE, |d| at_rest(&d["session"]));
    let (live, folded) = (run.items(), run.folded(&s12).items);
    let last = &kinds(&live)[live.len().saturating_sub(5)..];
    j.guard(
        "the text and its call show in order ahead of the error, and the log folds to the same",
        failed
            && rested
            && last == ["user", "thinking", "assistant", "tool", "assistant"]
            && replies_and_streaming(&live)[3] == (half, false)
            && without_ids_and_origin(json!(live)) == without_ids_and_origin(json!(folded)),
        json!({ "live": kinds(&live), "log": kinds(&folded), "replies": replies_and_streaming(&live) }),
    );

    std::fs::write(stub.join("control.json"), "{}").expect("reset opencode stub control");
    j.step("a rewind that relaunches the agent without the removed turns gives no warning");
    let target = live
        .iter()
        .find(|it| matches!(&it.kind, ItemKind::User { text, .. } if text == "E2E_INTERLEAVED"))
        .map(|it| it.id.clone())
        .unwrap_or_default();
    run.act(|m, cx| m.rewind(&target, "E2E_INTERLEAVED", cx));
    let (cut, _) = run.until(|items| replies_and_streaming(items) == [(plain, false)]);
    let (rested, dump) = run.wait(SETTLE, |d| {
        at_rest(&d["session"]) && d["session"]["phase"] == "inSync"
    });
    let toast = dump["shell"]["toast"]["message"].clone();
    run.act(|m, cx| {
        m.send_message("E2E_AFTER_REWIND".into(), vec![], None, cx);
    });
    let recalls = "model=stub-free earlier=[E2E_PLAIN]";
    let (forgot, _) =
        run.until(|items| replies_and_streaming(items) == [(plain, false), (recalls, false)]);
    run.wait(SETTLE, |d| at_rest(&d["session"]));
    j.guard(
        "the chat ends before that message, no toast says the agent remembers, and it doesn't",
        cut && rested && toast.is_null() && forgot,
        json!({ "cut": cut, "toast": toast, "replies": replies_and_streaming(&run.items()) }),
    );

    j.step("Clear keeps the model for an adopted OpenCode session opened from the sessions list");
    let (oc_ws, oc_worktree) = run.workstream(&mut j, &project, "Adopted opencode");
    let s13 = run.start_on(
        &mut j,
        &oc_ws,
        Stage::General,
        "E2E_OC_ADOPT",
        None,
        (Harness::Opencode, Some("opencode/stub-other-free")),
    );
    run.worktrees.insert(s13.clone(), oc_worktree);
    j.alias(&s13, "$SESSION_13");
    let (oc_opened, _) = run.open(&s13);
    let (oc_ready, _) = run.wait(SETTLE, |d| {
        at_rest(&d["session"])
            && d["shell"]["controls"]["harness"] == json!("opencode")
            && d["shell"]["controls"]["model"]["active"]
                == json!("opencode:opencode/stub-other-free")
    });
    let oc_cleared = run.compose("/clear");
    let (oc_confirm, _) = run.wait(SETTLE, |d| painted(d, "clear-context-confirm"));
    let oc_confirmed = !oc_confirm || run.press("clear-context-confirm");
    let (oc_unbound, d_oc_unbound) = run.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    let oc_unbound_kept = d_oc_unbound["shell"]["controls"]["harness"] == json!("opencode")
        && d_oc_unbound["shell"]["controls"]["model"]["active"]
            == json!("opencode:opencode/stub-other-free");
    let oc_typed = run.tab().is_some_and(|tab| {
        let composer = run.cx.read(|cx| tab.read(cx).composer(cx));
        composer.is_some_and(|composer| {
            run.window
                .update(&mut run.cx, |_, window, cx| {
                    composer.update(cx, |c, cx| c.type_text("E2E_OC_AFTER_CLEAR", window, cx))
                })
                .is_ok()
        })
    });
    let oc_sent = oc_typed && run.press("composer:send");
    let (oc_restarted, d_oc_after) = run.wait(SETTLE, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != s13)
            && at_rest(&d["session"])
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("model=stub-other-free"))
                })
            })
    });
    let oc_after_id = text(&d_oc_after, "/session/id");
    let oc_after_row = io
        .handle()
        .block_on(client.list_sessions(oc_ws.clone()))
        .ok()
        .and_then(|rows| rows.into_iter().find(|r| r.id == oc_after_id));
    j.guard(
        "/clear on an adopted OpenCode chat keeps its harness and model",
        oc_opened
            && oc_ready
            && oc_cleared
            && oc_confirmed
            && oc_unbound
            && oc_unbound_kept
            && oc_sent
            && oc_restarted
            && oc_after_row.as_ref().is_some_and(|r| {
                r.harness == Harness::Opencode
                    && r.model.as_deref() == Some("opencode/stub-other-free")
            }),
        json!({
            "unboundKept": oc_unbound_kept,
            "after": oc_after_row.as_ref().map(|r| json!({
                "harness": r.harness.as_str(),
                "model": r.model,
            })),
        }),
    );

    j.step("the bar names the model a chat runs when the Ollama model picked for it leaves Settings before its first message");
    let select_ollama = |run: &mut Run, models: &[&str]| {
        let models = models.iter().map(|m| m.to_string()).collect();
        io.handle()
            .block_on(client.ollama_set_selected_models(models))
            .expect("select Ollama models");
        let nav = run.cx.read(|cx| run.desktop.read(cx).navigation.clone());
        nav.update(&mut run.cx, |n, cx| {
            n.services.settings.update(cx, |s, cx| s.refresh(cx))
        });
    };
    let active = |d: &Value| d["shell"]["controls"]["model"]["active"].clone();
    let clear = |run: &mut Run| {
        run.compose("/clear")
            && run.wait(SETTLE, |d| painted(d, "clear-context-confirm")).0
            && run.press("clear-context-confirm")
            && run
                .wait(SETTLE, |d| {
                    d["session"].is_null()
                        && painted(d, "composer:input")
                        && !painted(d, "clear-context-confirm")
                })
                .0
    };
    let send = |run: &mut Run, ws: &str, message: &str| {
        let composer = run
            .tab()
            .and_then(|tab| run.cx.read(|cx| tab.read(cx).composer(cx)));
        let typed = composer.is_some_and(|composer| {
            run.window
                .update(&mut run.cx, |_, window, cx| {
                    composer.update(cx, |c, cx| c.type_text(message, window, cx))
                })
                .is_ok()
        });
        let sent = typed && run.press("composer:send");
        let (answered, d) = run.wait(SETTLE, |d| {
            d["session"]["link"] == json!("attached")
                && at_rest(&d["session"])
                && d["session"]["rows"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|r| r["kind"] == "assistant"))
        });
        let id = text(&d, "/session/id");
        let row = io
            .handle()
            .block_on(client.list_sessions(ws.to_string()))
            .ok()
            .and_then(|rows| rows.into_iter().find(|r| r.id == id));
        (sent && answered, active(&d), row)
    };
    VisualTestContext::from_window(run.window, &run.cx)
        .simulate_resize(gpui::size(px(1400.), px(1800.)));
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        settings.providers.opencode.selected_models = vec!["opencode/stub-free".into()];
        client
            .set_app_settings(settings)
            .await
            .expect("select an OpenCode model");
    });
    let picked = "opencode:ollama/e2e-llama";
    select_ollama(&mut run, &["e2e-llama"]);
    let picked_row = format!("status:model:{picked}");
    let bar_picked = clear(&mut run)
        && run.press("status:model")
        && run.wait(SETTLE, |d| painted(d, &picked_row)).0
        && run.press(&picked_row)
        && run.wait(SETTLE, |d| active(d) == json!(picked)).0;
    select_ollama(&mut run, &[]);
    let (fell_back, d_fell_back) = run.wait(SETTLE, |d| active(d) != json!(picked));
    let (started, shown, row) = send(&mut run, &oc_ws, "E2E_OC_FALLBACK");
    let ran = row.and_then(|r| r.model);
    select_ollama(&mut run, &["e2e-llama"]);
    let relisted = run.press("status:model") && run.wait(SETTLE, |d| painted(d, &picked_row)).0;
    let shown_relisted = active(&run.dump());
    run.press("status:model");
    let cleared = clear(&mut run);
    let shown_cleared = active(&run.dump());
    let (started_again, shown_again, row_again) = send(&mut run, &oc_ws, "E2E_OC_FALLBACK_AGAIN");
    let ran_again = row_again.and_then(|r| r.model);
    let names = |shown: &Value, ran: &Option<String>| {
        ran.as_ref()
            .is_some_and(|m| *shown == json!(format!("opencode:{m}")))
    };
    j.guard(
        "the bar and the session agree after the send, with the model back in Settings, and after /clear",
        bar_picked
            && fell_back
            && started
            && names(&shown, &ran)
            && ran.as_deref() == Some("opencode/stub-free")
            && active(&d_fell_back) == shown
            && relisted
            && shown_relisted == shown
            && cleared
            && shown_cleared == shown
            && started_again
            && names(&shown_again, &ran_again)
            && ran_again == ran,
        json!({
            "beforeSend": active(&d_fell_back),
            "answered": started && started_again,
            "shown": shown,
            "ran": ran,
            "shownRelisted": shown_relisted,
            "shownCleared": shown_cleared,
            "shownAgain": shown_again,
            "ranAgain": ran_again,
        }),
    );

    j.step("a chat another device takes out of Bypass clears to a chat that asks");
    let mode = |d: &Value| d["shell"]["controls"]["permission"]["mode"].clone();
    let bypass = Some(PermissionMode::BypassPermissions);
    let open_in_bypass = |run: &mut Run, j: &mut Journey, title: &str, alias: &str| {
        let (ws, worktree) = run.workstream(j, &project, title);
        let id = run.start(j, &ws, Stage::General, "E2E_BYPASS", bypass);
        run.worktrees.insert(id.clone(), worktree);
        j.alias(&id, alias);
        let opened = run.open(&id).0
            && run
                .wait(SETTLE, |d| {
                    at_rest(&d["session"]) && mode(d) == json!("bypassPermissions")
                })
                .0;
        (ws, id, opened)
    };
    let (ws, s14, opened) = open_in_bypass(&mut run, &mut j, "Bypass taken back", "$SESSION_14");
    io.handle()
        .block_on((run.oracle).set_session_permission_mode(s14, Some(PermissionMode::Default)))
        .expect("another device's change");
    let (asks, _) = run.wait(SETTLE, |d| mode(d) == json!("default"));
    let cleared = clear(&mut run);
    let after_clear = mode(&run.dump());
    let (started, _, row) = send(&mut run, &ws, "E2E_AFTER_BYPASS");
    let next = row.map(|r| (r.harness, r.requested_permission_mode));
    j.guard(
        "with nothing picked here, the next chat does not start in Bypass again",
        opened
            && asks
            && cleared
            && after_clear == json!("default")
            && started
            && next == Some((Harness::Claude, None)),
        json!({ "afterClear": after_clear, "nextAsked": next.and_then(|n| n.1) }),
    );

    j.step(
        "an opened chat still in Bypass clears to Bypass, which does not outlive an OpenCode chat",
    );
    let (ws, _, opened) = open_in_bypass(&mut run, &mut j, "Bypass kept", "$SESSION_15");
    let cleared = clear(&mut run);
    let kept = mode(&run.dump());
    let pick = |run: &mut Run, model: &str| {
        let row = format!("status:model:{model}");
        run.press("status:model")
            && run.wait(SETTLE, |d| painted(d, &row)).0
            && run.press(&row)
            && run.wait(SETTLE, |d| active(d) == json!(model)).0
    };
    let to_opencode = pick(&mut run, "opencode:opencode/stub-free");
    let (ran_opencode, _, row) = send(&mut run, &ws, "E2E_OC_BETWEEN");
    let between = row.map(|r| (r.harness, r.requested_permission_mode));
    let cleared_again = clear(&mut run);
    let to_claude = pick(&mut run, "claude:haiku");
    let back = mode(&run.dump());
    let (started, _, row) = send(&mut run, &ws, "E2E_BACK_ON_CLAUDE");
    let next = row.map(|r| (r.harness, r.requested_permission_mode));
    j.guard(
        "the chat after it keeps Bypass, OpenCode does not run in it, and Claude asks again afterwards",
        opened
            && cleared
            && kept == json!("bypassPermissions")
            && to_opencode
            && ran_opencode
            && between == Some((Harness::Opencode, None))
            && cleared_again
            && to_claude
            && back == json!("default")
            && started
            && next == Some((Harness::Claude, None)),
        json!({
            "afterClear": kept,
            "openCodeAsked": between.and_then(|b| b.1),
            "backOnClaude": back,
            "nextAsked": next.and_then(|n| n.1),
        }),
    );

    j.step("shutdown");
    run.cx.update(|cx| cx.quit());
    let stopped = io.handle().block_on(server.shutdown(&client));
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code() }),
    );
    j.finish();
}
