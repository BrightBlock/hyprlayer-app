//! The GPUI transcript against Tauri's `TranscriptView`: its column and insets, a background
//! subagent that runs until its task ends, the user message toolbar, and an Edit's diff on hover.
//! A turn replays `fixtures/transcript-showcase.jsonl` through `goal_stub`'s `script`. Needs
//! `--features gpui`.
#![cfg(unix)] // windows: not yet ported

use std::time::Duration;

use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const SHOWCASE: &str = include_str!("../fixtures/transcript-showcase.jsonl");

fn start(io: &Io, j: &mut Journey, client: &RpcClient, ws: &str, input: &str) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            input.into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    io.handle()
        .block_on(j.call(
            client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    session.id
}

fn rows(dump: &Value) -> Vec<Value> {
    dump["session"]["rows"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn row_id(dump: &Value, kind: &str, text: &str) -> Option<String> {
    rows(dump)
        .into_iter()
        .find(|r| r["kind"] == kind && r["text"].as_str().is_some_and(|t| t.contains(text)))
        .and_then(|r| r["id"].as_str().map(str::to_string))
}

fn running(dump: &Value, id: &str) -> Option<bool> {
    rows(dump)
        .into_iter()
        .find(|r| r["id"] == id)
        .and_then(|r| r["running"].as_bool())
}

fn open(shell: &mut Shell, ws: &str, reply: &str) -> (bool, Value) {
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.wait(SETTLE, |d| row_id(d, "assistant", reply).is_some())
}

#[test]
fn gpui_transcript() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_transcript", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = |j: &mut Journey, title: &str, alias: &str| {
        let view = io
            .handle()
            .block_on(create_workstream(j, &client, &project, title));
        let id = text(&view, "/item/id");
        j.alias(&id, alias);
        id
    };
    let short = created(&mut j, "Short", "$WS_SHORT");
    let shown = created(&mut j, "Showcase", "$WS_SHOWCASE");
    let quiet = start(&io, &mut j, &client, &short, "E2E_SHORT");
    j.alias(&quiet, "$SHORT_SESSION");

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400., 860.);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);

    j.step("a short transcript sits in Tauri's column: 90% of the pane less its 20px padding, centred, 20px under the tab strip");
    let (opened, d) = open(&mut shell, &short, "counter is 1");
    let first = row_id(&d, "user", "E2E_SHORT").unwrap_or_default();
    let bounds = |shell: &mut Shell, id: &str| {
        shell.bounds_of(id).map(|b| {
            [
                f32::from(b.origin.x),
                f32::from(b.origin.y),
                f32::from(b.size.width),
                f32::from(b.size.height),
            ]
        })
    };
    let pane = bounds(&mut shell, "pane:1").unwrap_or_default();
    let list = bounds(&mut shell, "transcript").unwrap_or_default();
    let row = bounds(&mut shell, &format!("row:{first}")).unwrap_or_default();
    let width = 0.9 * (pane[2] - 40.);
    let inset = 20. + (pane[2] - 40. - width) / 2.;
    let near = |a: f32, b: f32| (a - b).abs() <= 1.;
    j.guard(
        "the column's width and inset match, the first row is 20px down, and no header strip sits above",
        opened
            && near(row[2], width)
            && near(row[0] - pane[0], inset)
            && near(row[1] - list[1], 20.)
            // The pane's 40px tab strip, then the transcript: a session header would add 28.
            && list[1] - pane[1] <= 41.,
        // The tab's title and the activity line land on their own time: only what is compared.
        json!({ "opened": opened, "pane": pane, "top": list[1], "row": row, "width": width, "inset": inset }),
    );

    j.step("a user message has Tauri's toolbar: copy, rewind and its time");
    let copy = format!("row:{first}:copy");
    let toolbar = painted(&shell.dump(), &copy)
        && painted(&shell.dump(), &format!("row:{first}:rewind"))
        && painted(&shell.dump(), &format!("row:{first}:time"));
    // Through the effects seam: the recorder holds the copy and the clipboard stays untouched.
    let copied = shell.click(&copy) && {
        let d = shell.dump();
        let recorded = d["effects"].as_array().is_some_and(|e| {
            e.iter()
                .any(|e| e["op"] == "copy" && e["text"] == "E2E_SHORT")
        });
        recorded && shell.clipboard_text().is_none()
    };
    j.guard(
        "its copy, rewind and time are painted, and copy records the prompt through the effects seam",
        toolbar && copied,
        json!({ "toolbar": toolbar, "copied": copied }),
    );

    j.step("a turn of every kind: the subagent runs in the background until its task ends");
    goal_stub::control(&sandbox, "script", SHOWCASE);
    let showcase = start(&io, &mut j, &client, &shown, "E2E_SHOWCASE");
    j.alias(&showcase, "$SHOWCASE_SESSION");
    let (opened, d) = open(&mut shell, &shown, "counter is");
    goal_stub::clear(&sandbox, "script");
    let explore = row_id(&d, "subagent", "Explore").unwrap_or_default();
    let before = running(&d, &explore);
    // Within this step: a step of its own here would take the Explore guard below as its own.
    let composer = |d: &Value| d["session"]["composer"].clone();
    let (waiting, w) = shell.wait(SETTLE, |d| {
        composer(d)["activity"]["label"] == "Waiting for 1 background agent to finish"
            && composer(d)["background"]
                .as_array()
                .is_some_and(|b| b.len() == 1)
            && painted(d, "activity")
            && painted(d, "composer:background")
    });
    j.guard(
        "while Explore runs, the activity bar waits for 1 background agent and the composer's chip counts 1 task",
        waiting,
        json!({ "activity": composer(&w)["activity"]["label"], "background": composer(&w)["background"] }),
    );
    // A spinning row and a pulsing chip must not redraw the view each frame: a 47fps idle
    // redraw grew a client to 45GB. The window moves timed transforms without the view.
    // The first frames may finish a one-off fade.
    let settling = shell.next_frames(20);
    let asked = shell.next_frames(20);
    j.guard(
        "with Explore still spinning and no turn running, twenty frames ask for no view redraw",
        asked == 0,
        json!({ "settling": settling, "redraws": asked }),
    );
    goal_stub::control_for(
        &sandbox,
        &showcase,
        "script",
        concat!(
            r#"{"type":"system","subtype":"task_notification","task_id":"t1","tool_use_id":"t-task","status":"completed","summary":"done","session_id":"{sid}"}"#,
            "\n",
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t-edit2","name":"Edit","input":{"file_path":"{cwd}/src/counter.rs","old_string":"a\nb","new_string":"a\nc"}}]},"session_id":"{sid}"}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t-edit2","content":"ok","is_error":false}]},"session_id":"{sid}"}"#,
        ),
    );
    let sent = io
        .handle()
        .block_on(client.send_user_message(
            showcase.clone(),
            "E2E_NEXT".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (ended, d) = shell.wait(SETTLE, |d| running(d, &explore) == Some(false));
    j.guard(
        "the Explore subagent shows running after its launch ack, and stops once its task ends",
        opened && before == Some(true) && sent && ended,
        json!({ "before": before, "after": running(&d, &explore) }),
    );

    j.step("an Edit's file card shows its diff on hover");
    let edit = rows(&d)
        .into_iter()
        .rev()
        .find(|r| {
            r["kind"] == "tool" && r["text"].as_str().is_some_and(|t| t.contains("counter.rs"))
        })
        .and_then(|r| r["id"].as_str().map(str::to_string))
        .unwrap_or_default();
    let card = format!("file:{edit}");
    let hovered = shell.hover(&card);
    let (diff, _) = shell.wait(SETTLE, |d| painted(d, &format!("diff:{edit}")));
    j.guard(
        "hovering the card opens the diff popover",
        hovered && diff,
        json!({ "hovered": hovered, "diff": diff }),
    );

    j.step("Rewind to here: the transcript ends before that message, its prompt is the draft again, and the next turn runs");
    {
        let users = |d: &Value| -> Vec<String> {
            rows(d)
                .into_iter()
                .filter(|r| r["kind"] == "user")
                .filter_map(|r| r["text"].as_str().map(str::to_string))
                .collect()
        };
        let answered = |d: &Value, prompt: &str| {
            rows(d)
                .iter()
                .skip_while(|r| {
                    r["kind"] != "user" || !r["text"].as_str().is_some_and(|t| t.contains(prompt))
                })
                .any(|r| r["kind"] == "assistant")
        };
        goal_stub::control_for(&sandbox, &showcase, "script", "");
        let mut d = Value::Null;
        let mut replied = true;
        for prompt in ["E2E_REWIND_A", "E2E_REWIND_B"] {
            let sent = io
                .handle()
                .block_on(client.send_user_message(
                    showcase.clone(),
                    prompt.into(),
                    Vec::new(),
                    None,
                    None,
                    None,
                ))
                .is_ok();
            let (done, dump) = shell.wait(SETTLE, |d| answered(d, prompt));
            replied &= sent && done;
            d = dump;
        }
        let shown = users(&d);
        let target = row_id(&d, "user", "E2E_REWIND_A").unwrap_or_default();
        let hovered = shell.hover(&format!("row:{target}"));
        let clicked = shell.click(&format!("row:{target}:rewind"));
        // The refold after the rewind brings in its boundary row.
        let (settled, d) = shell.wait(SETTLE, |d| {
            let s = &d["session"];
            users(d).len() + 2 == shown.len()
                && !users(d).iter().any(|t| t.contains("E2E_REWIND"))
                && s["kinds"]
                    .as_array()
                    .is_some_and(|k| k.iter().any(|k| k == "rewound"))
                && s["phase"] == "inSync"
                && s["state"] != "starting"
        });
        let draft = d["session"]["composer"]["text"].clone();
        let toast = d["shell"]["toast"]["message"].clone();
        let stdin = sandbox
            .root
            .join("goal-control")
            .join(&showcase)
            .join("stdin.log");
        let control =
            std::fs::read_to_string(stdin).is_ok_and(|s| s.contains("rewind_conversation"));
        let resent = shell.click("composer:send");
        let (ran, after) = shell.wait(SETTLE, |d| {
            answered(d, "E2E_REWIND_A") && users(d).len() + 1 == shown.len()
        });
        j.guard(
            "rewinding to the next-to-last message cuts the transcript before it, makes its prompt the draft and warns the agent kept its memory; sending the draft runs the turn again",
            replied
                && hovered
                && clicked
                && settled
                && draft == "E2E_REWIND_A"
                && toast.as_str().is_some_and(|m| m.starts_with("Rewound the transcript only"))
                && resent
                && ran,
            json!({
                "before": shown,
                "rewound": users(&d),
                "draft": draft,
                "toast": toast,
                "rewindControl": control,
                "after": users(&after),
            }),
        );
    }

    shell.quit();
    j.finish();
}
