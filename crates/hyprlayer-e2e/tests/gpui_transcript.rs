//! Transcript layout and interaction: its column and insets, a background
//! subagent that runs until its task ends, the user message toolbar, and an Edit's diff on hover.
//! A turn replays `fixtures/transcript-showcase.jsonl` through `goal_stub`'s `script`. Needs
//! `--features gpui`.

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::plans::shared_thoughts;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const STUB_RECAP: &str = "You asked for a count, and the counter is now 2.";
const SHOWCASE: &str = include_str!("../fixtures/transcript-showcase.jsonl");
const PLAN_DOC: &str = "# Saturating counter\n\n## Phase 1: Count\n\n- [ ] Raise it\n";
const PLAN_TURN: &str = concat!(
    r##"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t-plan","name":"ExitPlanMode","input":{"plan":"# Ship plan\n\n## Phase 1: Count\n\n- [ ] Raise it\n\n## Phase 2: Ship\n\n- [ ] Tag it\n"}}]},"session_id":"{sid}"}"##,
    "\n",
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t-plan","content":"ok","is_error":false}]},"session_id":"{sid}"}"#,
);
/// A Skill tool call, its launch result, and the instructions claude injects after it.
const SKILL_TURN: &str = concat!(
    r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t-skill","name":"Skill","input":{"skill":"review"}}]},"session_id":"{sid}"}"#,
    "\n",
    r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t-skill","content":"Launching skill: review","is_error":false}]},"session_id":"{sid}"}"#,
    "\n",
    r#"{"type":"user","isSynthetic":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: /skills/review\n\n# Review\n\nRead the diff first."}]},"session_id":"{sid}"}"#,
);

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

/// The shown workstream's tabs as (key, title), in order.
fn tab_set(dump: &Value) -> Vec<(Option<String>, String)> {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
    .map(|t| {
        (
            t["key"].as_str().map(str::to_string),
            t["title"].as_str().unwrap_or_default().to_string(),
        )
    })
    .collect()
}

/// Reads the live list again until it carries `session`'s `title`, as a retitle announces nothing.
fn listed_title(shell: &mut Shell, session: &str, title: &str) -> bool {
    let deadline = Instant::now() + SETTLE;
    std::iter::from_fn(|| {
        (Instant::now() < deadline).then(|| {
            let (id, title) = (session.to_string(), title.to_string());
            shell.nav(|n, _, cx| n.sessions.update(cx, |q, cx| q.invalidate(cx)));
            shell.wait(Duration::from_millis(300), |_| false);
            shell.nav(move |n, _, cx| {
                (n.sessions.read(cx).last().into_iter().flatten())
                    .any(|a| a.session.id == id && a.session.title.as_deref() == Some(&title))
            })
        })
    })
    .any(|hit| hit)
}

/// Ninety steps, each a markdown report with a table and code, then a tool call and its output.
fn long_turn() -> String {
    let table = (0..8)
        .map(|k| {
            format!(
                "| `mod_{k}` | {} | Check the error path in step {k} |",
                100 + k * 7
            )
        })
        .collect::<Vec<_>>()
        .join("\\n");
    let output = (0..40)
        .map(|k| format!("line {k}: let x = bump(x);"))
        .collect::<Vec<_>>()
        .join("\\n");
    (0..90)
        .flat_map(|i| {
            let report = format!(
                "## Step {i}\\n\\nWhat I found, with **bold** points and `code`:\\n\\n- A finding long enough to wrap across the column\\n- Another\\n\\n| Module | Lines | Notes |\\n|---|---|---|\\n{table}\\n\\n```rust\\nfn bump(n: u32) -> u32 {{ n.saturating_add({i}) }}\\n```"
            );
            [
                format!(r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{report}"}}]}},"session_id":"{{sid}}"}}"#),
                format!(r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t-long-{i}","name":"Bash","input":{{"command":"grep -rn bump src/"}}}}]}},"session_id":"{{sid}}"}}"#),
                format!(r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t-long-{i}","content":"{output}","is_error":false}}]}},"session_id":"{{sid}}"}}"#),
            ]
        })
        .collect::<Vec<_>>()
        .join("\n")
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

fn row_of<'a>(dump: &'a Value, id: &str) -> &'a Value {
    dump["session"]["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id))
        .unwrap_or(&Value::Null)
}

fn last_row(dump: &Value) -> Option<String> {
    rows(dump)
        .last()
        .and_then(|r| r["id"].as_str().map(str::to_string))
}

/// The transcript's bottom less the last row's: what is left under the final message.
fn space_under(shell: &mut Shell, dump: &Value) -> Option<f32> {
    let row = shell.bounds_of(&format!("row:{}", last_row(dump)?))?;
    let list = shell.bounds_of("transcript")?;
    Some(f32::from(list.bottom()) - f32::from(row.bottom()))
}

fn open(shell: &mut Shell, ws: &str, session: &str, reply: &str) -> (bool, Value) {
    shell.open_session(ws, session, SETTLE);
    shell.wait(SETTLE, |d| row_id(d, "assistant", reply).is_some())
}

/// The first row painted: the one at the top of the transcript's view.
fn top_row(shell: &mut Shell) -> Option<String> {
    rows(&shell.dump())
        .iter()
        .filter_map(|r| r["id"].as_str())
        .find(|id| shell.bounds_of(&format!("row:{id}")).is_some())
        .map(str::to_string)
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

    j.step("a short transcript sits in the centred column: 90% of the pane less its 20px padding, 20px under the tab strip");
    let (opened, d) = open(&mut shell, &short, &quiet, "counter is 1");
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

    j.step("a user message has the message toolbar: copy, rewind and its time");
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
    let feedback = shell.dump()["session"]["copied"] == first.as_str();
    let (reverted, _) = shell.wait(SETTLE, |d| d["session"]["copied"].is_null());
    j.guard(
        "the copy button says Copied, then goes back after 1.2s",
        copied && feedback && reverted,
        json!({ "feedback": feedback, "reverted": reverted }),
    );

    j.step("a turn of every kind: the subagent runs in the drawer until its task ends");
    goal_stub::control(&sandbox, "script", SHOWCASE);
    let showcase = start(&io, &mut j, &client, &shown, "E2E_SHOWCASE");
    j.alias(&showcase, "$SHOWCASE_SESSION");
    let (opened, d) = open(&mut shell, &shown, &showcase, "counter is");
    goal_stub::clear(&sandbox, "script");
    // Measured now, while the reply's tail sits whole above the composer; guarded below.
    let headings = row_id(&d, "assistant", "# Heading one").unwrap_or_default();
    let notes = row_id(&d, "assistant", "Notes on").unwrap_or_default();
    let (_, m) = shell.wait(SETTLE, |d| {
        painted(d, &format!("row:{headings}")) && painted(d, &format!("row:{notes}"))
    });
    let heading_row = bounds(&mut shell, &format!("row:{headings}")).unwrap_or_default();
    let notes_row = bounds(&mut shell, &format!("row:{notes}")).unwrap_or_default();
    // The table's last body row: the notes row ends on it.
    shell.move_to(gpui::point(
        gpui::px(notes_row[0] + 24.),
        gpui::px(notes_row[1] + notes_row[3] - 8.),
    ));
    let hovered_table = shell.dump()["session"]["markdown"].clone();
    let prose = m["session"]["markdown"].clone();
    let explore =
        |d: &Value| row_id(d, "subagent", "Explore").or_else(|| row_id(d, "agent", "Survey"));
    let absent = explore(&d).is_none();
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
    j.note("explore.settling", json!(settling));
    j.guard(
        "with Explore still running and no turn running, twenty frames ask for no view redraw",
        asked == 0,
        json!({ "redraws": asked }),
    );
    let jump = "composer:background:t-task";
    let listed = shell.click("composer:background") && shell.wait(SETTLE, |d| painted(d, jump)).0;
    let picked = shell.click(jump);
    let (revealed, r) = shell.wait(SETTLE, |d| {
        painted(d, "drawer:detail:0") && !painted(d, jump)
    });
    j.guard(
        "Explore's row in the composer's background list closes the list and opens it in the drawer",
        listed && picked && revealed,
        json!({
            "listed": listed,
            "listOpen": painted(&r, jump),
            "drawer": composer(&r)["drawer"]["rows"][0]["title"],
            "open": composer(&r)["drawer"]["rows"][0]["open"],
        }),
    );
    shell.click("drawer:minimize");
    shell.wait(SETTLE, |d| painted(d, "drawer:strip"));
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
    let (ended, d) = shell.wait(SETTLE, |d| {
        composer(d)["drawer"].is_null() && explore(d).is_some()
    });
    let left = explore(&d).map(|id| row_of(&d, &id)["kind"].clone());
    j.guard(
        "Explore stays out of the transcript while it runs, and leaves one line once its task ends",
        opened && absent && sent && ended,
        json!({ "absentWhileRunning": absent, "left": left }),
    );

    j.step("an assistant reply's markdown keeps the .md metrics");
    // h1 26 + 4 + 1px rule + 12, then p 23 + 12, h2 12 + 23 + 12, h3 4 + 19 + 12, h4 4 + 18 + 12:
    // index.css's margins collapsed (a heading's gap is max(prev mb, mt); p is my-3) on whole-pixel
    // line boxes, BodyLg's 23px lines, the first heading flush and the last line's margin dropped.
    // WHY: Windows rounds the line boxes WebKit floors (`type_scale::line_height`): h2 24, h3 20, p 24.
    let expected = match cfg!(windows) {
        true => 43. + 36. + 48. + 36. + 36. + 36. + 34. + 24.,
        false => 43. + 35. + 47. + 35. + 35. + 35. + 34. + 23.,
    };
    j.guard(
        "a row of h1-h4, each over a one-line paragraph, matches expected markdown layout height",
        (heading_row[3] - expected).abs() <= 1.,
        json!({ "offBy": (heading_row[3] - expected).abs().round() }),
    );
    j.guard(
        "hovering a table's body row lights nothing: markdown tables have no row hover",
        notes_row[3] > 0. && hovered_table["tableRowHover"] == false,
        json!({ "markdown": hovered_table }),
    );
    j.guard(
        "streamed prose shows whole, without Claude's word fade",
        prose["streamFade"] == false,
        json!({ "markdown": prose }),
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
        let shown_toast = d["shell"]["toast"].clone();
        let toast = shown_toast["message"].clone();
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
        j.guard(
            "the rewind's warning is a warn toast with the expected title and body",
            shown_toast["message"] == "Rewound the transcript only"
                && shown_toast["tone"] == "warn"
                && shown_toast["body"]
                    == "The agent still remembers the removed turns. Its memory couldn't be truncated in place.",
            json!({
                "message": shown_toast["message"],
                "tone": shown_toast["tone"],
                "body": shown_toast["body"],
            }),
        );

        j.step("a send a rewind cuts before its echo arrived is not kept for the next launch");
        let stored = sandbox.root.join("desktop/config/native-unsent.json");
        let holds = |text: &str| std::fs::read_to_string(&stored).is_ok_and(|s| s.contains(text));
        let stdin = sandbox
            .root
            .join("goal-control")
            .join(&showcase)
            .join("stdin.log");
        let reads = |text: &str| {
            std::fs::read_to_string(&stdin)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.contains(text))
                .count()
        };
        // The server's half held: the send goes out, its echo never comes back.
        shell.link().stalled.store(true, Relaxed);
        let typed = shell.click("composer:input");
        shell.clear_field();
        shell.type_text("E2E_CUT");
        let sent = shell.click("composer:send");
        let (kept, _) = shell.wait(SETTLE, |_| holds("E2E_CUT"));
        let target = row_id(&shell.dump(), "user", "E2E_REWIND_A").unwrap_or_default();
        let hovered = shell.hover(&format!("row:{target}"));
        let clicked = shell.click(&format!("row:{target}:rewind"));
        shell.link().stalled.store(false, Relaxed);
        let (settled, d) = shell.wait(SETTLE, |d| {
            !users(d)
                .iter()
                .any(|t| t.contains("E2E_REWIND") || t.contains("E2E_CUT"))
                && d["session"]["phase"] == "inSync"
                && d["session"]["state"] != "starting"
        });
        let (dropped, _) = shell.wait(SETTLE, |_| !holds("E2E_CUT"));
        // Long enough for a send handed back to go out again.
        shell.wait(Duration::from_secs(3), |_| false);
        let once = reads("E2E_CUT");
        j.guard(
            "the saved copy held the unechoed send, the rewind cuts it, and the copy drops it without sending it again",
            typed && sent && kept && hovered && clicked && settled && dropped && once == 1,
            json!({
                "kept": kept,
                "settled": settled,
                "rewound": users(&d),
                "dropped": dropped,
                "reads": once,
            }),
        );
    }

    j.step("a plan card names its phases, and a second click closes the preview it opened");
    goal_stub::control_for(&sandbox, &showcase, "script", PLAN_TURN);
    let asked = io
        .handle()
        .block_on(client.send_user_message(
            showcase.clone(),
            "E2E_PLAN".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let card = "plan:t-plan";
    let (planned, d) = shell.wait(SETTLE, |d| painted(d, card));
    goal_stub::control_for(&sandbox, &showcase, "script", "");
    let plan = rows(&d)
        .into_iter()
        .find(|r| r["kind"] == "plan")
        .and_then(|r| r["id"].as_str().map(str::to_string))
        .unwrap_or_default();
    let meta = row_of(&d, &plan)["meta"].clone();
    // WHY: the rewind's toast may outlive the steps since, and it occludes the card beneath it.
    shell.click("toast:dismiss");
    shell.wait(SETTLE, |d| d["shell"]["toast"].is_null());
    shell.click(card);
    let (opened, o) = shell.wait(SETTLE, |d| {
        d["session"]["preview"]["toolUseId"] == "t-plan" && row_of(d, &plan)["active"] == true
    });
    shell.click(card);
    let (closed, c) = shell.wait(SETTLE, |d| {
        d["session"]["preview"].is_null() && row_of(d, &plan)["active"].is_null()
    });
    j.guard(
        "the card's meta reads Plan · 2 phases; a click opens its preview and marks it active, another closes both",
        asked && planned && meta == "Plan · 2 phases" && opened && closed,
        json!({
            "meta": meta,
            "opened": { "preview": o["session"]["preview"]["toolUseId"], "active": row_of(&o, &plan)["active"] },
            "closed": { "preview": c["session"]["preview"], "active": row_of(&c, &plan)["active"] },
        }),
    );

    j.step("a skill chip's hover says what a click shows");
    goal_stub::control_for(&sandbox, &showcase, "script", SKILL_TURN);
    let asked = io
        .handle()
        .block_on(client.send_user_message(
            showcase.clone(),
            "E2E_SKILL".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (listed, d) = shell.wait(SETTLE, |d| rows(d).iter().any(|r| r["kind"] == "skill"));
    goal_stub::control_for(&sandbox, &showcase, "script", "");
    let skill = rows(&d)
        .into_iter()
        .find(|r| r["kind"] == "skill")
        .and_then(|r| r["id"].as_str().map(str::to_string))
        .unwrap_or_default();
    let chip = format!("row:{skill}:skill");
    let hovered = shell.wait(SETTLE, |d| painted(d, &chip)).0 && shell.hover(&chip);
    let tip = format!("{chip}:tip");
    let (tipped, _) = shell.wait(Duration::from_secs(5), |d| painted(d, &tip));
    j.guard(
        "hovering the chip shows its tooltip",
        asked && listed && hovered && tipped,
        json!({ "listed": listed, "hovered": hovered, "tooltip": tipped }),
    );

    j.step("a written plan doc's card takes the doc's heading and the doc-with-lines icon");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let doc = shared.join("plans").join("saturating-counter.md");
    std::fs::create_dir_all(doc.parent().expect("a plans dir")).expect("create the plans dir");
    std::fs::write(&doc, PLAN_DOC).expect("write the plan");
    let write = json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [{
            "type": "tool_use", "id": "t-plan-doc", "name": "Write",
            "input": { "file_path": doc.display().to_string(), "content": PLAN_DOC },
        }]},
        "session_id": "{sid}",
    });
    let done = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t-plan-doc","content":"ok","is_error":false}]},"session_id":"{sid}"}"#;
    goal_stub::control_for(&sandbox, &showcase, "script", &format!("{write}\n{done}"));
    let asked = io
        .handle()
        .block_on(client.send_user_message(
            showcase.clone(),
            "E2E_PLAN_DOC".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let card = "plan:t-plan-doc";
    let doc_card = |d: &Value| {
        rows(d)
            .into_iter()
            .rev()
            .find(|r| r["kind"] == "plan")
            .unwrap_or(Value::Null)
    };
    // The meta's time arrives with the doc's read, and so does the title.
    let (read, d) = shell.wait(SETTLE, |d| {
        painted(d, card)
            && doc_card(d)["meta"]
                .as_str()
                .is_some_and(|m| m.split(" · ").count() == 3)
            && row_id(d, "assistant", "counter is").is_some()
            && last_row(d).is_some_and(|id| row_of(d, &id)["kind"] == "assistant")
    });
    goal_stub::control_for(&sandbox, &showcase, "script", "");
    let titled = doc_card(&d);
    j.guard(
        "the card reads Saturating counter, not the file name, beside the docText icon",
        asked && read && titled["title"] == "Saturating counter" && titled["icon"] == "DocText",
        json!({ "read": read, "title": titled["title"], "icon": titled["icon"] }),
    );

    j.step("a plan card's click to preview hint needs 340px of content width");
    let hint = format!("{card}:hint");
    let measure = |shell: &mut Shell| {
        shell.next_frames(2);
        let width = shell
            .bounds_of(card)
            .map_or(0., |b| f32::from(b.size.width));
        let shown = painted(&shell.dump(), &hint);
        // The probe fills the padding box; the content box is 13px in each side.
        (width, shown, width - 26. >= 340.)
    };
    let (wide_card, wide_hint, wide_fits) = measure(&mut shell);
    shell.resize(1180., 860.);
    let (narrow_card, narrow_hint, narrow_fits) = measure(&mut shell);
    shell.resize(1400., 860.);
    shell.wait(SETTLE, |d| d["session"]["following"] == true);
    j.guard(
        "the hint shows on the wide card and hides on the narrow one, each by its content width",
        wide_fits && !narrow_fits && wide_hint == wide_fits && narrow_hint == narrow_fits,
        json!({
            "wide": { "card": wide_card, "hint": wide_hint },
            "narrow": { "card": narrow_card, "hint": narrow_hint },
        }),
    );

    j.step("a final assistant message leaves 12px more under it than a final user message");
    let (_, d) = shell.wait(SETTLE, |d| d["session"]["following"] == true);
    let assistant_space = space_under(&mut shell, &d);
    goal_stub::control_for(&sandbox, &showcase, "hold", "");
    let held = io
        .handle()
        .block_on(client.send_user_message(
            showcase.clone(),
            "E2E_HELD_GAP".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (user_last, d) = shell.wait(SETTLE, |d| {
        d["session"]["following"] == true
            && last_row(d).is_some_and(|id| {
                row_of(d, &id)["kind"] == "user"
                    && row_of(d, &id)["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("E2E_HELD_GAP"))
            })
    });
    shell.next_frames(2);
    let user_space = space_under(&mut shell, &d);
    let _ = std::fs::remove_file(
        sandbox
            .root
            .join("goal-control")
            .join(&showcase)
            .join("hold"),
    );
    goal_stub::control(&sandbox, "release", "");
    let (replied, _) = shell.wait(SETTLE, |d| {
        last_row(d).is_some_and(|id| row_of(d, &id)["kind"] == "assistant")
            && d["session"]["streaming"] != true
    });
    j.guard(
        "under the final reply sits 12px more than under the final user message",
        held && user_last
            && replied
            && assistant_space
                .zip(user_space)
                .is_some_and(|(a, u)| (a - u - 12.).abs() <= 1.),
        json!({
            "held": held,
            "userLast": user_last,
            "replied": replied,
            "assistant": assistant_space,
            "user": user_space,
        }),
    );

    j.step("a message from another agent shows its kind, and Open agent opens that agent's tab, titled as its row is");
    let scout_ws = created(&mut j, "Scout", "$WS_SCOUT");
    let scout = start(&io, &mut j, &client, &scout_ws, "E2E_SCOUT");
    j.alias(&scout, "$SCOUT_SESSION");
    io.handle()
        .block_on(j.call(
            &client,
            Request::SetSessionTitle {
                session_id: scout.clone(),
                title: Some("Scout title".into()),
            },
        ))
        .expect("set_session_title");
    let retitled = listed_title(&mut shell, &scout, "Scout title");
    let report = "## E2E_INCOMING\n\n**Verdict:** pass\nsecond line\n\n| check | result |\n|---|---|\n| fmt | pass |";
    let from = format!("[from agent \"Scout\" · {scout}]\n{report}");
    let delivered = io
        .handle()
        .block_on(client.send_user_message(showcase.clone(), from, Vec::new(), None, None, None))
        .is_ok();
    let (arrived, d) = shell.wait(SETTLE, |d| {
        rows(d)
            .iter()
            .any(|r| r["kind"] == "user" && r["incoming"]["body"].is_string())
    });
    let incoming = rows(&d)
        .into_iter()
        .find(|r| r["kind"] == "user" && r["incoming"].is_object())
        .unwrap_or_default();
    let link = format!("row:{}:link:0", incoming["id"].as_str().unwrap_or_default());
    let linked = shell.click(&link);
    let (reached, r) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == scout_ws.as_str()
            && d["session"]["id"] == scout.as_str()
    });
    j.guard(
        "the row carries the agent kind and its Open agent link, which shows the sender's workstream and tab",
        delivered
            && arrived
            && incoming["incoming"]["kind"] == "agent"
            && incoming["incoming"]["links"] == json!(["Open agent"])
            && linked
            && reached,
        json!({
            "incoming": incoming["incoming"],
            "linked": linked,
            "reached": reached,
            "route": r["shell"]["route"]["workstream"],
        }),
    );
    // The rendered text: no `##`, `**` or pipes, and the report's single line break kept.
    j.guard(
        "the report under the header renders as Markdown",
        incoming["incoming"]["body"]
            == "E2E_INCOMING\nVerdict: pass\nsecond line\ncheck result\nfmt pass",
        json!({ "body": incoming["incoming"]["body"] }),
    );
    j.guard(
        "the sender's workstream, never opened here, holds only its tab, titled by the server",
        retitled && tab_set(&r) == [(Some(scout.clone()), "Scout title".into())],
        json!({ "tabs": tab_set(&r) }),
    );

    j.step("a message from another project's Lead shows that project's name on its card");
    shell.nav({
        let shown = shown.clone();
        move |n, _, cx| n.open_workstream(&shown, cx)
    });
    let _ = shell.wait(SETTLE, |d| d["session"]["id"] == showcase.as_str());
    let peer =
        "[from another project's Lead \"storefront\" · peer-lead-id]\n\nCheck the order fields.";
    let sent_peer = io
        .handle()
        .block_on(client.send_user_message(
            showcase.clone(),
            peer.into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (peer_arrived, d) = shell.wait(SETTLE, |d| {
        rows(d).iter().any(|r| {
            r["kind"] == "user"
                && r["incoming"]["title"] == "Message from Lead Engineer, storefront"
        })
    });
    let peer_card = rows(&d)
        .into_iter()
        .find(|r| {
            r["kind"] == "user"
                && r["incoming"]["title"] == "Message from Lead Engineer, storefront"
        })
        .unwrap_or_default();
    j.guard(
        "the card names the sending project and carries no broken same-project Open agent link",
        sent_peer && peer_arrived && peer_card["incoming"]["links"] == json!([]),
        json!({ "incoming": peer_card["incoming"] }),
    );
    let back = format!("workstreams:{short}");
    shell.click(&back);
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == short.as_str() && d["session"]["id"] == quiet.as_str()
    });

    j.step("Open agent on a sender that has ended opens its tab from its workstream's sessions, titled as its row is, not a not-found toast");
    let gone = start(&io, &mut j, &client, &shown, "E2E_GONE");
    j.alias(&gone, "$GONE_SESSION");
    io.handle()
        .block_on(j.call(
            &client,
            Request::SetSessionTitle {
                session_id: gone.clone(),
                title: Some("Ghost title".into()),
            },
        ))
        .expect("set_session_title");
    let ended = io.handle().block_on(async {
        let killed = client.kill_session(gone.clone()).await.is_ok();
        let deadline = std::time::Instant::now() + SETTLE;
        loop {
            let listed = (client.list_active_sessions().await.ok())
                .is_none_or(|rows| rows.iter().any(|a| a.session.id == gone));
            if !listed || std::time::Instant::now() > deadline {
                return killed && !listed;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let from = format!("[from agent \"Ghost\" · {gone}]\nE2E_FROM_GONE");
    let delivered = io
        .handle()
        .block_on(client.send_user_message(quiet.clone(), from, Vec::new(), None, None, None))
        .is_ok();
    let from_gone = |d: &Value| {
        rows(d)
            .into_iter()
            .find(|r| r["kind"] == "user" && r["incoming"].is_object())
    };
    let (arrived, d) = shell.wait(SETTLE, |d| from_gone(d).is_some());
    let link = format!(
        "row:{}:link:0",
        from_gone(&d)
            .and_then(|r| r["id"].as_str().map(str::to_string))
            .unwrap_or_default()
    );
    let linked = shell.click(&link);
    let active = |d: &Value| {
        let pane = &d["shell"]["tabs"]["panes"][0];
        (pane["tabs"].as_array().into_iter().flatten())
            .find(|t| t["id"] == pane["active"])
            .and_then(|t| t["key"].as_str().map(str::to_string))
    };
    let (reached, r) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == shown.as_str()
            && active(d).as_deref() == Some(gone.as_str())
    });
    j.guard(
        "the ended sender's tab opens in its workstream",
        ended
            && delivered
            && arrived
            && linked
            && reached
            && r["shell"]["toast"]["message"] != "Agent not found",
        json!({
            "ended": ended,
            "arrived": arrived,
            "linked": linked,
            "route": r["shell"]["route"]["workstream"],
            "active": active(&r),
        }),
    );
    let gone_title = tab_set(&r)
        .into_iter()
        .find(|(key, _)| key.as_deref() == Some(gone.as_str()))
        .map(|(_, title)| title);
    j.guard(
        "its tab reads the server's title",
        gone_title.as_deref() == Some("Ghost title"),
        json!({ "title": gone_title }),
    );
    let back = format!("workstreams:{short}");
    shell.click(&back);
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == short.as_str() && d["session"]["id"] == quiet.as_str()
    });

    j.step("a turn that ends with the window in the background gets a recap line; one that ends in view doesn't");
    let activity = |d: &Value| d["session"]["composer"]["activity"].clone();
    let send = |text: &str| {
        io.handle()
            .block_on(client.send_user_message(
                quiet.clone(),
                text.into(),
                Vec::new(),
                None,
                None,
                None,
            ))
            .is_ok()
    };
    let ended = |d: &Value, prompt: &str| {
        rows(d)
            .iter()
            .skip_while(|r| {
                r["kind"] != "user" || !r["text"].as_str().is_some_and(|t| t.contains(prompt))
            })
            .any(|r| r["kind"] == "assistant")
            && activity(d)["detail"]
                .as_str()
                .is_some_and(|t| t.starts_with("done "))
    };
    shell.set_active(false);
    let away = send("E2E_AWAY");
    let (recapped, a) = shell.wait(SETTLE, |d| activity(d)["recap"] == STUB_RECAP);
    shell.set_active(true);
    j.guard(
        "the turn that ended while the window was inactive shows the recap",
        away && recapped,
        json!({ "recap": activity(&a)["recap"] }),
    );
    let here = send("E2E_HERE");
    let (done, _) = shell.wait(SETTLE, |d| ended(d, "E2E_HERE"));
    // Long enough for a recap the in-view turn should not have asked for to land.
    let (_, h) = shell.wait(Duration::from_secs(3), |_| false);
    j.guard(
        "the next turn, which ends in view, clears it and asks for none",
        here && done && activity(&h)["recap"].is_null(),
        json!({ "done": done, "recap": activity(&h)["recap"] }),
    );

    j.step("another device's turn: a skeleton holds its place until it's pulled");
    let oracle = io.handle().block_on(async {
        let oracle = server.connect().await;
        oracle
            .announce_client("e2e-oracle".into(), "Oracle".into(), Vec::new())
            .await
            .expect("announce the oracle");
        oracle
    });
    shell.resize(1400., 620.);
    let lines: Vec<String> = (1..=40).map(|n| format!("Foreign line {n}.")).collect();
    let foreign = json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": lines.join("\n\n") }] },
        "session_id": "{sid}",
    });
    goal_stub::control_for(&sandbox, &quiet, "script", &foreign.to_string());
    let sent = io
        .handle()
        .block_on(oracle.send_user_message(
            quiet.clone(),
            "E2E_FOREIGN".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (behind, b) = shell.wait(SETTLE, |d| {
        d["session"]["phase"] == "behind" && painted(d, "transcript:held")
    });
    let avatars: Vec<[f32; 4]> = (0..2)
        .filter_map(|i| bounds(&mut shell, &format!("transcript:held:avatar:{i}")))
        .collect();
    let rows_apart = avatars
        .get(1)
        .zip(avatars.first())
        .map(|(second, first)| second[1] - first[1]);
    j.guard(
        "while behind, the skeleton shows two rows, each a 22px avatar beside its bars, static",
        sent && behind
            && avatars.len() == 2
            && avatars.iter().all(|a| near(a[2], 22.) && near(a[3], 22.))
            && b["session"]["held"]["shimmer"] == false,
        json!({
            "behind": behind,
            "avatars": avatars.iter().map(|a| [a[2], a[3]]).collect::<Vec<_>>(),
            "rowsApart": rows_apart,
            "held": b["session"]["held"],
        }),
    );
    // A pull applies the held items in one step, so `syncing` never lasts a frame here.
    let pulled = shell.click("composer:pull");

    j.step("the New from line stays until it's read past through the top of the transcript");
    let (landed, l) = shell.wait(SETTLE, |d| {
        pulled && d["session"]["phase"] == "inSync" && d["session"]["divider"].is_string()
    });
    let unseen = landed && !painted(&l, "transcript:divider");
    let middle = shell
        .bounds_of("transcript")
        .map(|b| b.center())
        .unwrap_or_default();
    let seen = (0..60).any(|_| {
        shell.scroll(middle, 2.);
        painted(&shell.dump(), "transcript:divider")
    });
    let kept = shell.dump()["session"]["divider"].is_string();
    shell.scroll(middle, -4000.);
    let (cleared, c) = shell.wait(SETTLE, |d| d["session"]["divider"].is_null());
    j.guard(
        "carried off by the pin it stays, seen it stays, and scrolled past the top it goes",
        unseen && seen && kept && cleared,
        json!({
            "divider": l["session"]["divider"],
            "unseen": unseen,
            "seen": seen,
            "kept": kept,
            "after": c["session"]["divider"],
        }),
    );

    j.step("the slash menu's row under the pointer becomes its active row on hover");
    let typed = shell.click("composer:input");
    shell.type_text("/");
    let (listed, _) = shell.wait(SETTLE, |d| {
        d["session"]["composer"]["menu"]["rows"]
            .as_array()
            .is_some_and(|r| r.len() >= 2)
            && painted(d, "composer:suggestion:1")
    });
    let hovered = shell.hover("composer:suggestion:1");
    let (followed, m) = shell.wait(Duration::from_secs(2), |d| {
        d["session"]["composer"]["menu"]["active"] == 1
    });
    shell.key("escape");
    shell.clear_field();
    j.guard(
        "hovering the second row makes it the active one",
        typed && listed && hovered && followed,
        json!({ "listed": listed, "active": m["session"]["composer"]["menu"]["active"] }),
    );

    j.step("typing in a long session's composer leaves its transcript alone");
    let long = created(&mut j, "Long", "$WS_LONG");
    goal_stub::control(&sandbox, "script", &long_turn());
    let long_session = start(&io, &mut j, &client, &long, "E2E_LONG");
    j.alias(&long_session, "$LONG_SESSION");
    let (opened, _) = open(&mut shell, &long, &long_session, "counter is");
    goal_stub::clear(&sandbox, "script");
    let focused = shell.click("composer:input");
    let count = |d: &Value, key: &str| d["session"][key].as_u64().unwrap_or_default();
    // The first character flips the draft flag the sync protocol reads, so it may redraw the transcript.
    shell.type_text("k");
    // A late recap or turn end redraws too: start from a transcript that has stopped changing.
    let mut before = shell.dump();
    for _ in 0..20 {
        shell.wait(Duration::from_millis(500), |_| false);
        let now = shell.dump();
        let settled = count(&now, "renders") == count(&before, "renders");
        before = now;
        if settled {
            break;
        }
    }
    let typed = "keep up with me";
    typed
        .chars()
        .skip(1)
        .for_each(|c| shell.type_text(&c.to_string()));
    let after = shell.dump();
    let delta = |key: &str| count(&after, key) - count(&before, key);
    let (rebuilds, renders) = (delta("rebuilds"), delta("renders"));
    let top_level = after["session"]["window"]["topLevel"]
        .as_u64()
        .unwrap_or_default();
    j.guard(
        "fourteen more keystrokes into a session longer than the mounted window neither rebuild nor redraw its transcript",
        opened
            && focused
            && after["session"]["composer"]["text"] == typed
            && top_level > 120
            && rebuilds == 0
            && renders == 0,
        json!({ "topLevel": top_level, "rebuilds": rebuilds, "renders": renders, "text": after["session"]["composer"]["text"] }),
    );

    j.step("a long session left open while followed keeps a bounded window mounted as turns land");
    shell.clear_field();
    // Ends on one folded run long enough to straddle where a re-tail by item would cut.
    let reads = (0..160)
        .flat_map(|i| {
            [
                format!(r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t-read-{i}","name":"Read","input":{{"file_path":"src/r{i}.rs"}}}}]}},"session_id":"{{sid}}"}}"#),
                format!(r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t-read-{i}","content":"fn r() {{}}","is_error":false}}]}},"session_id":"{{sid}}"}}"#),
            ]
        })
        .collect::<Vec<_>>()
        .join("\n");
    goal_stub::control(&sandbox, "script", &format!("{}\n{reads}", long_turn()));
    shell.type_text("E2E_LONG_AGAIN");
    let sent = shell.key("enter");
    let (replied, d) = shell.wait(SETTLE, |d| {
        row_id(d, "assistant", "counter is 2").is_some() && d["session"]["painted"] == true
    });
    goal_stub::clear(&sandbox, "script");
    let top_level = d["session"]["window"]["topLevel"]
        .as_u64()
        .unwrap_or_default();
    let mounted = rows(&d).len();
    let whole = rows(&d).iter().any(|r| {
        r["kind"] == "group"
            && r["text"]
                .as_str()
                .is_some_and(|t| t.contains("read 160 files"))
    });
    // Opening mounts the newest 120 rows; a pinned start would mount about 300 more.
    j.guard(
        "a second long turn into the open, followed session re-tails the window by whole rows instead of mounting every row since it opened",
        sent && replied
            && d["session"]["following"] == true
            && top_level > 400
            && mounted < 240
            && whole,
        // How the stub's lines batch moves the count within the bound, so only the bound is kept.
        json!({ "topLevel": top_level, "bounded": mounted < 240, "wholeRun": whole, "following": d["session"]["following"] }),
    );

    j.step("read scrolled up, turns that land elsewhere neither grow the window nor move what the reader sees");
    let middle = shell
        .bounds_of("transcript")
        .map(|b| b.center())
        .unwrap_or_default();
    shell.scroll(middle, 40.);
    let (away, _) = shell.wait(SETTLE, |d| d["session"]["following"] == false);
    // Bounds are clipped to what shows, so a row that starts in view is one that can be seen to move.
    let top = shell
        .bounds_of("transcript")
        .map(|b| b.top())
        .unwrap_or_default();
    let seen = rows(&shell.dump())
        .iter()
        .filter_map(|r| r["id"].as_str().map(|id| format!("row:{id}")))
        .find_map(|id| {
            shell
                .bounds_of(&id)
                .filter(|b| b.origin.y > top + gpui::px(1.))
                .map(|b| (id, b.origin.y))
        });
    let landed = |n: u32| {
        io.handle()
            .block_on(client.send_user_message(
                long_session.clone(),
                format!("E2E_ELSEWHERE_{n}"),
                Vec::new(),
                None,
                None,
                None,
            ))
            .is_ok()
    };
    let window = |d: &Value, key: &str| d["session"]["window"][key].as_u64().unwrap_or_default();
    goal_stub::control(&sandbox, "script", &long_turn());
    let sent = (1..=2).all(|n| {
        let before = window(&shell.dump(), "topLevel");
        landed(n)
            && shell
                .wait(SETTLE, |d| window(d, "topLevel") >= before + 182)
                .0
    });
    goal_stub::clear(&sandbox, "script");
    let (_, d) = shell.wait(Duration::from_secs(2), |_| false);
    let still = seen.as_ref().is_some_and(|(id, y)| {
        shell
            .bounds_of(id)
            .is_some_and(|b| (f32::from(b.origin.y) - f32::from(*y)).abs() < 1.)
    });
    let mounted = rows(&d).len();
    let held = window(&d, "end") < window(&d, "topLevel");
    j.guard(
        "two long turns from another client land while the reader is scrolled up: the window holds its end, a row in view stays put, and a pill leads to the latest",
        away && sent
            && d["session"]["following"] == false
            && mounted < 240
            && held
            && still
            && painted(&d, "transcript:latest"),
        json!({ "bounded": mounted < 240, "held": held, "stayedPut": still, "pill": painted(&d, "transcript:latest") }),
    );

    j.step("scrolling back down pages through the held turns in a bounded window, then re-tails at the bottom");
    // Settled first: a late delta would re-tail on its own and hide a missing re-tail on return.
    let count = |d: &Value, key: &str| d["session"][key].as_u64().unwrap_or_default();
    let mut settled = shell.dump();
    for _ in 0..20 {
        shell.wait(Duration::from_millis(500), |_| false);
        let now = shell.dump();
        let still = count(&now, "rebuilds") == count(&settled, "rebuilds");
        settled = now;
        if still {
            break;
        }
    }
    let mut widest = 0;
    let mut back = false;
    for _ in 0..80 {
        shell.scroll(middle, -400.);
        let d = shell.dump();
        widest = widest.max(rows(&d).len());
        if d["session"]["following"] == true {
            back = true;
            break;
        }
    }
    let (retailed, d) = shell.wait(SETTLE, |d| {
        rows(d).len() <= 150 && window(d, "end") == window(d, "topLevel")
    });
    let newest =
        last_row(&d).is_some_and(|id| row_of(&d, &id)["text"].as_str() == Some("counter is 4"));
    j.guard(
        "back at the bottom the window holds the newest reply and re-tails without another turn",
        back && retailed
            && newest
            && widest < 240
            && d["session"]["following"] == true
            && !painted(&d, "transcript:latest"),
        json!({ "back": back, "retailed": retailed, "newest": newest, "pagedBounded": widest < 240 }),
    );

    j.step("dragging a sidebar's edge leaves a chat at the bottom pinned there in every frame, and only the user's own scroll lets go");
    let foot = |shell: &mut Shell| {
        shell.next_frames(1);
        let d = shell.dump();
        (d["session"]["following"] == true)
            .then(|| space_under(shell, &d))
            .flatten()
    };
    let to_bottom = |shell: &mut Shell| {
        shell.chord("session.scrollBottom");
        shell.next_frames(3);
        foot(shell)
    };
    let rest = to_bottom(&mut shell);
    let mut pinned_through = |id: &str, grab: f32| {
        let edge = shell.bounds_of(id)?;
        let from = gpui::point(edge.left() + gpui::px(grab), edge.center().y);
        let path = [-20., -40., -60., -30., 30., 0.]
            .map(|dx| from + gpui::point(gpui::px(dx), gpui::px(0.)));
        let mut frames = Vec::new();
        shell.drag_through(from, &path, |shell| frames.push(foot(shell)));
        let held = frames.iter().all(|gap| {
            gap.zip(rest)
                .is_some_and(|(gap, rest)| (gap - rest).abs() < 1.)
        });
        to_bottom(&mut shell).map(|_| held)
    };
    let aside_inside = pinned_through("changes-resize", 6.);
    let aside_outside = pinned_through("changes-resize", 1.5);
    let projects = pinned_through("sidebar-resize", 1.5);
    j.guard(
        "each way across, grabbed on either side of the edge, the last message stays the same distance from the foot",
        [aside_inside, aside_outside, projects] == [Some(true); 3],
        json!({ "asideInside": aside_inside, "asideOverTheChat": aside_outside, "projects": projects }),
    );
    let let_go = |shell: &mut Shell| shell.dump()["session"]["following"] == false;
    shell.scroll(middle, 10.);
    let wheel = let_go(&mut shell);
    to_bottom(&mut shell);
    shell.click("composer:input");
    shell.key("pageup");
    let page_up = let_go(&mut shell);
    to_bottom(&mut shell);
    let list = shell.bounds_of("transcript").unwrap_or_default();
    shell.drag(
        gpui::point(list.right() - gpui::px(6.), list.top() + gpui::px(100.)),
        gpui::point(list.right() - gpui::px(6.), list.top() + gpui::px(100.)),
    );
    let scrollbar = let_go(&mut shell);
    let back = to_bottom(&mut shell).is_some();
    j.guard(
        "the wheel, Page Up and the scrollbar each let go",
        wheel && page_up && scrollbar && back,
        json!({ "wheel": wheel, "pageUp": page_up, "scrollbar": scrollbar, "backAtTheBottom": back }),
    );

    j.step("a narrower window reflows what a reader is on without taking their place, and focusing the composer leaves it");
    shell.scroll(middle, 40.);
    let (away, _) = shell.wait(SETTLE, |d| d["session"]["following"] == false);
    let reading = top_row(&mut shell);
    shell.resize(640., 860.);
    shell.next_frames(3);
    let narrow = top_row(&mut shell);
    let focused = shell.click("composer:input");
    shell.next_frames(3);
    let typing = top_row(&mut shell);
    shell.resize(1400., 860.);
    shell.next_frames(3);
    let wide = top_row(&mut shell);
    let held = |now: &Option<String>| reading.is_some() && *now == reading;
    j.guard(
        "the row at the top of the view stays there through a narrow window, a composer click and back",
        away && focused && held(&narrow) && held(&typing) && held(&wide),
        json!({ "away": away, "narrow": held(&narrow), "focused": held(&typing), "wide": held(&wide) }),
    );

    j.step("sequential calls, each its own assistant message with a task update between, fold into one counted row");
    let sequential = (1..=4)
        .flat_map(|i| {
            [
                format!(r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t-seq-{i}","name":"Bash","input":{{"command":"sleep 3 && echo {i}","description":"Wait 3 seconds then print {i}"}}}}],"usage":{{"input_tokens":3,"cache_read_input_tokens":{}}}}},"session_id":"{{sid}}"}}"#, 58000 + i * 100),
                format!(r#"{{"type":"system","subtype":"task_notification","task_id":"t-bg-{i}","tool_use_id":"t-seq-{i}","status":"completed","summary":"done","session_id":"{{sid}}"}}"#),
                format!(r#"{{"type":"user","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t-seq-{i}","content":"{i}","is_error":false}}]}},"session_id":"{{sid}}"}}"#),
            ]
        })
        .chain([
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t-seq-read","name":"Read","input":{"file_path":"README.md"}}]},"session_id":"{sid}"}"#.to_string(),
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t-seq-read","content":"readme","is_error":false}]},"session_id":"{sid}"}"#.to_string(),
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":""},{"type":"text","text":"Ran them in order."}]},"session_id":"{sid}"}"#.to_string(),
        ])
        .collect::<Vec<_>>()
        .join("\n");
    goal_stub::control(&sandbox, "script", &sequential);
    let folded_session = start(&io, &mut j, &client, &shown, "E2E_SEQUENTIAL");
    j.alias(&folded_session, "$SEQUENTIAL_SESSION");
    let (replied, d) = open(&mut shell, &shown, &folded_session, "Ran them in order.");
    goal_stub::clear(&sandbox, "script");
    let groups: Vec<Value> = rows(&d)
        .into_iter()
        .filter(|r| r["kind"] == "group")
        .collect();
    j.guard(
        "four Bash calls and a Read, each its own assistant message, read as one row, not five",
        replied
            && groups.len() == 1
            && groups[0]["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("Ran 4 shell commands, read 1 file")),
        json!({ "groups": groups.iter().map(|g| g["text"].clone()).collect::<Vec<_>>() }),
    );

    j.step("a tag the chat doesn't render shows as written, from its first characters on");
    let reply = "Asks for <notes> & <b>tags</b> export";
    let chunk = |text: &str| {
        format!(
            r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}},"session_id":"{{sid}}","parent_tool_use_id":null}}"#
        )
    };
    let turn = [
        chunk("Asks for <not"),
        "@sleep 5000".into(),
        chunk("es> &"),
        "@sleep 5000".into(),
        format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{reply}"}}]}},"session_id":"{{sid}}"}}"#
        ),
    ];
    goal_stub::control(&sandbox, "script", &turn.join("\n"));
    goal_stub::control(&sandbox, "hold", "");
    let tagged = start(&io, &mut j, &client, &shown, "E2E_TAGGED");
    j.alias(&tagged, "$TAGGED_SESSION");
    shell.open_session(&shown, &tagged, SETTLE);
    shell.wait(SETTLE, |d| row_id(d, "user", "E2E_TAGGED").is_some());
    goal_stub::control(&sandbox, "release", "");
    let read = |shell: &mut Shell, text: &str| {
        let (_, d) = shell.wait(SETTLE, |d| {
            row_id(d, "assistant", text).is_some_and(|id| painted(d, &format!("row:{id}")))
        });
        let row = row_id(&d, "assistant", text)
            .and_then(|id| shell.bounds_of(&format!("row:{id}")))
            .unwrap_or_default();
        let inset = gpui::point(gpui::px(1.), gpui::px(4.));
        let copied = shell.copy_across(row.origin + inset, row.bottom_right() - inset);
        (copied, f32::from(row.size.height))
    };
    let half = read(&mut shell, "Asks for <not");
    let closed = read(&mut shell, "Asks for <notes>");
    let whole = read(&mut shell, reply);
    goal_stub::clear(&sandbox, "script");
    goal_stub::clear(&sandbox, "hold");
    j.guard(
        "the half-arrived tag and the whole one read as written on a row that keeps its height, and bold stays bold",
        half.0 == "Asks for <not"
            && closed.0 == "Asks for <notes> &"
            && whole.0 == "Asks for <notes> & tags export"
            && half.1 > 0.
            && half.1 == closed.1,
        json!({ "half": half.0, "closed": closed.0, "whole": whole.0, "grew": closed.1 - half.1 }),
    );

    shell.quit();
    j.finish();
}
