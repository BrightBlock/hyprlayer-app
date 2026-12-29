use std::time::{Duration, Instant};

use gpui::{Bounds, Focusable as _, Pixels};
use hyprlayer_core::models::{AgentControlLevel, PtyAgentState, SessionEvent};
use hyprlayer_core::{Harness, PermissionMode, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, appears, env_var, launch_log, launch_pty, set_engine, set_level,
    stage_pty_hook_claude, tool_text, update_settings,
};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, keystrokes, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
/// `message_lead` answers once the Lead's harness has launched.
const LEAD_START: Duration = Duration::from_secs(120);
const COLUMNS: [&str; 5] = ["planning", "implementing", "waiting", "review", "merged"];
/// `PipelineBoard`: `px-6`, `gap-3.5`, `min-w-[200px]`.
const PAD: f32 = 24.0;
const GAP: f32 = 20.0;
const MIN: f32 = 190.0;
const ROW_PAD: f32 = 10.0;

fn lead(dump: &Value) -> &Value {
    &dump["shell"]["lead"]
}

fn column(dump: &Value, key: &str) -> Vec<String> {
    (dump["shell"]["board"]["columns"][key]
        .as_array()
        .into_iter())
    .flatten()
    .filter_map(|id| id.as_str().map(str::to_string))
    .collect()
}

fn tab_title(dump: &Value, key: &str) -> Option<String> {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
    .find(|t| t["key"] == key)
    .and_then(|t| t["title"].as_str().map(str::to_string))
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

fn agent_tab() -> (Option<String>, String) {
    (None, "Agent".into())
}

/// Polls the desktop's live list until it reads `session` as working, or not.
fn listed(shell: &mut Shell, session: &str, working: bool) -> bool {
    let deadline = Instant::now() + SETTLE;
    std::iter::from_fn(|| {
        (Instant::now() < deadline).then(|| {
            shell.wait(Duration::from_millis(200), |_| false);
            let id = session.to_string();
            shell.nav(move |n, _, cx| {
                (n.sessions.read(cx).last().into_iter().flatten())
                    .any(|a| a.session.id == id && a.session.working == working)
            })
        })
    })
    .any(|hit| hit)
}

fn scripts_shown(dump: &Value) -> bool {
    dump["shell"]["scripts"]["dock"]["shown"] == "open"
}

fn dock_painted(dump: &Value) -> bool {
    (dump["painted"].as_array().into_iter().flatten())
        .any(|p| p.as_str().is_some_and(|p| p.starts_with("scripts-dock")))
}

/// A started session with no text of its own, so its row has neither title nor preview.
fn start(io: &Io, j: &mut Journey, client: &RpcClient, ws: &str, stage: Stage) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            stage,
            String::new(),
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

/// Polls the server's PTY list until `terminal` reads `state`.
async fn pty_reads(client: &RpcClient, terminal: &str, state: PtyAgentState) -> bool {
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        let listed = client.list_pty_agents(None).await.into_iter().flatten();
        if listed
            .into_iter()
            .any(|a| a.terminal_id == terminal && a.state == state)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn workstream(io: &Io, j: &mut Journey, client: &RpcClient, project: &str, title: &str) -> String {
    let view = io
        .handle()
        .block_on(create_workstream(j, client, project, title));
    text(&view, "/item/id")
}

/// Each column's bounds, in `PipelineBoard`'s order.
fn columns(shell: &mut Shell) -> Vec<Option<Bounds<Pixels>>> {
    COLUMNS
        .iter()
        .map(|key| shell.bounds_of(&format!("column:{key}")))
        .collect()
}

/// `flex-1 min-w-[200px]` under `px-6 gap-3.5`: equal columns sharing the page, 200 at least, the
/// row scrolling past that. A clipped column records only its visible part, so only those ending
/// inside the page are measured; `all` asks that every column does.
fn sized(shell: &mut Shell, all: bool) -> (bool, Value) {
    let page = shell.bounds_of("board-page");
    let cols = columns(shell);
    let Some(page) = page else {
        return (false, json!({ "painted": false }));
    };
    let x = |b: &Bounds<Pixels>| f32::from(b.origin.x);
    let w = |b: &Bounds<Pixels>| f32::from(b.size.width);
    let edge = x(&page) + w(&page);
    let share = ((w(&page) - 2.0 * PAD - 4.0 * GAP) / 5.0).max(MIN);
    let near = |a: f32, b: f32| (a - b).abs() <= 1.0;
    let whole: Vec<Bounds<Pixels>> = cols
        .iter()
        .map_while(|c| c.filter(|c| x(c) + w(c) < edge - 0.5))
        .collect();
    let first = whole.first().is_some_and(|c| near(x(c) - x(&page), PAD));
    let widths = whole.iter().all(|c| near(w(c), share));
    let gaps = whole
        .windows(2)
        .all(|p| near(x(&p[1]) - x(&p[0]), share + GAP));
    let count = if all { COLUMNS.len() } else { 3 };
    // Off the golden: the measured layout, for a failure's cause.
    eprintln!(
        "board at {}: page {:?} columns {:?}",
        f32::from(shell.bounds().size.width),
        (x(&page), w(&page)),
        cols.iter()
            .map(|c| c.map(|c| (x(&c), w(&c))))
            .collect::<Vec<_>>()
    );
    let ok = first && widths && gaps && whole.len() >= count;
    let evidence =
        json!({ "first": first, "widths": widths, "gaps": gaps, "whole": whole.len() >= count });
    (ok, evidence)
}

/// What claude 2.1.337 streams for an auto-compaction inside a turn.
fn auto_compaction() -> String {
    let boundary = json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": { "trigger": "auto", "pre_tokens": 167_000, "post_tokens": 4_700 },
        "session_id": "{sid}",
    });
    let summary = "This session is being continued from a previous conversation that ran out of context. E2E_SUMMARY";
    let injected = json!({
        "type": "user",
        "message": { "role": "user", "content": [{ "type": "text", "text": summary }] },
        "isSynthetic": true,
        "session_id": "{sid}",
    });
    format!("{boundary}\n{injected}")
}

fn tool_call(id: usize, name: &str, input: Value) -> String {
    let call = json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{ "type": "tool_use", "id": format!("toolu-now-{id}"), "name": name, "input": input }],
        },
        "session_id": "{sid}",
    });
    let result = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "tool_result", "tool_use_id": format!("toolu-now-{id}"), "content": "ok" }],
        },
        "session_id": "{sid}",
    });
    format!("{call}\n{result}")
}

fn table_row<'a>(dump: &'a Value, key: &str) -> &'a Value {
    &dump["shell"]["board"]["table"][key]
}

struct TableFit {
    one_line: bool,
    lined_up: bool,
    full_width: bool,
    now: f32,
    workstream: f32,
}

fn table_fit(shell: &mut Shell, keys: &[&str]) -> TableFit {
    shell.next_frames(2);
    let edges = |b: Bounds<Pixels>| (f32::from(b.left()), f32::from(b.right()));
    let near = |a: f32, b: f32| (a - b).abs() <= 1.0;
    let mut bounds = |id: String| shell.bounds_of(&id);
    let head = |bounds: &mut dyn FnMut(String) -> Option<Bounds<Pixels>>, name: &str| {
        bounds(format!("table-head:{name}")).map(edges)
    };
    let columns = ["workstream", "agent", "now"].map(|name| (name, head(&mut bounds, name)));
    let rows: Vec<Bounds<Pixels>> = (keys.iter())
        .filter_map(|key| bounds(format!("table-row:{key}")))
        .collect();
    let lined_up = keys.iter().all(|key| {
        columns.iter().all(|(name, head)| {
            let cell = bounds(format!("table-{name}:{key}")).map(edges);
            match (cell, head) {
                (Some(cell), Some(head)) => near(cell.0, head.0) && near(cell.1, head.1),
                (None, None) => true,
                _ => false,
            }
        })
    });
    let cells: Vec<f32> = (keys.iter())
        .filter_map(|key| bounds(format!("table-now:{key}")))
        .map(|b| f32::from(b.size.height))
        .collect();
    let mut tops: Vec<(f32, f32)> = (rows.iter())
        .map(|b| (f32::from(b.top()), f32::from(b.size.height)))
        .collect();
    tops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let one_line = rows.len() == keys.len()
        && cells.len() == keys.len()
        && cells.iter().all(|h| near(*h, cells[0]) && *h < tops[0].1)
        && tops.iter().all(|(_, h)| near(*h, tops[0].1))
        && tops.windows(2).all(|p| p[0].0 + p[0].1 <= p[1].0 + 0.5);
    let now = columns[2].1.unwrap_or_default();
    let workstream = columns[0].1.unwrap_or_default();
    let full_width = rows
        .first()
        .is_some_and(|row| f32::from(row.right()) - now.1 <= ROW_PAD * 2.0);
    eprintln!("table: rows {tops:?} cells {cells:?} columns {columns:?}");
    TableFit {
        one_line,
        lined_up,
        full_width,
        now: now.1 - now.0,
        workstream: workstream.1 - workstream.0,
    }
}

#[test]
fn gpui_board_lead() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    hyprlayer_e2e::codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(codex_home.join("auth.json"), "{}").unwrap();
    let mut j = Journey::new("gpui_board_lead", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let board = workstream(&io, &mut j, &client, &project, "Board check");
    j.alias(&board, "$BOARD");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);

    j.step("the Lead's own workstream stays off the board once the Lead has a session");
    let row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (docked, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_LEAD");
    shell.key("enter");
    let (started, d) = shell.wait(LEAD_START, |d| {
        lead(d)["session"].is_string() && lead(d)["workstream"].is_string()
    });
    let own = text(lead(&d), "/workstream");
    j.alias(&own, "$LEAD_WS");
    shell.wait(SETTLE, |d| lead(d)["dock"] == "open");
    shell.click("lead-dock-minimize");
    let (closed, d) = shell.wait(SETTLE, |d| {
        lead(d)["dock"] == "closed" && !d["shell"]["board"]["columns"].is_null()
    });
    let shown: Vec<String> = COLUMNS.iter().flat_map(|c| column(&d, c)).collect();
    j.guard(
        "no column holds the Lead's workstream, and Planning holds only Board check",
        docked && started && closed && !shown.contains(&own) && column(&d, "planning") == [board.clone()],
        json!({ "columns": d["shell"]["board"]["columns"], "branches": d["shell"]["board"]["branches"] }),
    );

    j.step("right-clicking a card with no PR omits merge-line items from its context menu");
    shell.right_click(&format!("card:{board}"));
    let (ctx_open, d_ctx) = shell.wait(SETTLE, |d| painted(d, "menu:attach-pr"));
    let no_merge_items = !painted(&d_ctx, "menu:merge-join")
        && !painted(&d_ctx, "menu:merge-next")
        && !painted(&d_ctx, "menu:merge-take-out");
    shell.key("escape");
    j.guard(
        "the card menu opens with Attach PR and no merge-line actions",
        ctx_open && no_merge_items,
        json!({ "open": ctx_open, "noMergeItems": no_merge_items }),
    );

    j.step("the board's columns share its width as `PipelineBoard`'s do, 200 at least");
    let (wide, wide_evidence) = sized(&mut shell, true);
    shell.resize(1180.0, 620.0);
    let (narrow, narrow_evidence) = sized(&mut shell, false);
    shell.resize(1400.0, 860.0);
    j.guard(
        "the columns start 24 in from the page, equal and 20 apart, all five whole at 1400 and the first three at 1180, where the row scrolls",
        wide && narrow,
        json!({ "1400": wide_evidence, "1180": narrow_evidence }),
    );

    j.step("the expanded Lead chat's status bar carries its session controls, and its sessions and scripts as `scriptsActiveWs`'s");
    let bar = [
        "status:model",
        "status:effort",
        "status-sessions",
        "scripts-button",
    ];
    let expanded = shell.click("lead-dock-expand");
    let (open, d) = shell.wait(SETTLE, |d| {
        lead(d)["dock"] == "open" && bar.iter().all(|id| painted(d, id))
    });
    let shown: Vec<(&str, bool)> = bar.iter().map(|id| (*id, painted(&d, id))).collect();
    j.guard(
        "expanded, the bar shows the Lead's model and effort, and the sessions and scripts buttons",
        expanded && open,
        json!(
            shown
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>()
        ),
    );
    let lead_session = text(lead(&d), "/session");
    let lead_row = format!("sessions:{lead_session}");
    let opened = shell.click("status-sessions");
    let (lists, _) = shell.wait(SETTLE, |d| painted(d, &lead_row));
    shell.click("status-sessions");
    shell.wait(SETTLE, |d| !painted(d, &lead_row));
    j.guard(
        "the sessions list it opens holds the Lead's session",
        opened && lists,
        json!({ "opened": opened, "listed": lists }),
    );
    let flipped = shell.click("scripts-button");
    let (flagged, d) = shell.wait(SETTLE, |d| scripts_shown(d) && dock_painted(d));
    let docked = dock_painted(&d);
    shell.click("scripts-button");
    let (unflagged, d) = shell.wait(SETTLE, |d| !scripts_shown(d) && !dock_painted(d));
    let undocked = !dock_painted(&d);
    j.guard(
        "the scripts button opens and closes the Lead's dock, which the board mounts while it is open",
        flipped && flagged && docked && unflagged && undocked,
        json!({ "flagged": flagged, "docked": docked, "unflagged": unflagged, "undocked": undocked }),
    );
    shell.click("lead-dock-minimize");
    let (down, d) = shell.wait(SETTLE, |d| {
        lead(d)["dock"] == "closed" && bar.iter().all(|id| !painted(d, id))
    });
    j.guard(
        "minimized, the bar shows none of them, as the board alone has no workstream",
        down,
        json!({ "dock": lead(&d)["dock"] }),
    );

    j.step("another client's Lead turn waits behind Load, and Send anyway leaves no New from line, as `handleSendAnyway`'s send clears it");
    shell.click("lead-dock-expand");
    shell.wait(SETTLE, |d| lead(d)["dock"] == "open");
    let oracle = io.handle().block_on(async {
        let oracle = server.connect().await;
        oracle
            .announce_client("e2e-oracle".into(), "Oracle".into(), Vec::new())
            .await
            .expect("announce the oracle");
        oracle
    });
    let user_rows = |d: &Value| -> Vec<String> {
        (lead(d)["chat"].as_array().into_iter().flatten())
            .filter(|r| r["kind"] == "user")
            .filter_map(|r| r["text"].as_str().map(str::to_string))
            .collect()
    };
    let foreign = io
        .handle()
        .block_on(oracle.send_user_message(
            lead_session.clone(),
            "E2E_ORACLE".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (held, _) = shell.wait(SETTLE, |d| painted(d, "transcript:held"));
    shell.click("composer:input");
    shell.type_text("E2E_DRAFT");
    shell.key("enter");
    let (guarded, _) = shell.wait(SETTLE, |d| painted(d, "composer:send-anyway"));
    shell.click("composer:send-anyway");
    let (sent, d) = shell.wait(SETTLE, |d| {
        let users = user_rows(d);
        users.iter().any(|t| t.starts_with("E2E_ORACLE"))
            && users.last().is_some_and(|t| t == "E2E_DRAFT")
            && lead(d)["chat"]
                .as_array()
                .and_then(|rows| rows.last())
                .is_some_and(|r| r["kind"] == "assistant")
    });
    j.guard(
        "the turn is held, then pulled in ahead of the draft with no New from line",
        foreign && held && guarded && sent && !painted(&d, "transcript:divider"),
        json!({
            "held": held,
            "guarded": guarded,
            "sent": sent,
            "divider": painted(&d, "transcript:divider"),
        }),
    );
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| lead(d)["dock"] == "closed");

    j.step("a card on an idle session opens its workstream with no session tab, as `openSession` gets no live sessionId");
    let idle = workstream(&io, &mut j, &client, &project, "Idle card");
    j.alias(&idle, "$IDLE");
    let idle_session = start(&io, &mut j, &client, &idle, Stage::Implement);
    j.alias(&idle_session, "$IDLE_SESSION");
    let idle_card = format!("card:{idle}");
    let settled = listed(&mut shell, &idle_session, false);
    let (carded, _) = shell.wait(SETTLE, |d| painted(d, &idle_card));
    let clicked = settled && carded && shell.click(&idle_card);
    let (seeded, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(idle) && !tab_set(d).is_empty()
    });
    j.guard(
        "its tabs are only the default Agent tab",
        clicked && seeded && tab_set(&d) == [agent_tab()],
        json!({ "tabs": tab_set(&d) }),
    );
    let row = format!("projects-lead:{project}");
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "lead-dock"));

    j.step("a card on a working session opens its tab after the default one, titled as its row is, which takes the server's title");
    let card = workstream(&io, &mut j, &client, &project, "Card");
    j.alias(&card, "$CARD");
    let card_session = start(&io, &mut j, &client, &card, Stage::Implement);
    j.alias(&card_session, "$CARD_SESSION");
    let card_id = format!("card:{card}");
    // The stub holds the turn until `release`, so the card's session stays working.
    goal_stub::control_for(&sandbox, &card_session, "hold", "");
    let sent = io
        .handle()
        .block_on(client.send_user_message(
            card_session.clone(),
            "E2E_HOLD".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let working = listed(&mut shell, &card_session, true);
    let (carded, _) = shell.wait(SETTLE, |d| painted(d, &card_id));
    let clicked = sent && working && carded && shell.click(&card_id);
    let (titled, d) = shell.wait(SETTLE, |d| tab_title(d, &card_session).is_some());
    j.guard(
        "with neither title nor preview, its tab reads its stage's label, Implement, after Agent",
        clicked
            && titled
            && tab_set(&d)
                == [
                    agent_tab(),
                    (Some(card_session.clone()), "Implement".into()),
                ],
        json!({ "tabs": tab_set(&d) }),
    );
    io.handle()
        .block_on(j.call(
            &client,
            Request::SetSessionTitle {
                session_id: card_session.clone(),
                title: Some("Card title".into()),
            },
        ))
        .expect("set_session_title");
    // A retitle announces nothing; the next read of the live list carries it.
    shell.nav(|n, _, cx| n.sessions.update(cx, |q, cx| q.invalidate(cx)));
    let (retitled, d) = shell.wait(SETTLE, |d| {
        tab_title(d, &card_session).as_deref() == Some("Card title")
    });
    j.guard(
        "once the server titles the session, the tab takes that title",
        retitled,
        json!({ "title": tab_title(&d, &card_session) }),
    );
    std::fs::write(sandbox.root.join("goal-control").join("release"), "")
        .expect("release the turn");

    j.step("a restored workstream opens on its newest session's tab alone, as `openSessionTab`'s blank state does");
    let restored = workstream(&io, &mut j, &client, &project, "Restored");
    j.alias(&restored, "$RESTORED");
    let restored_session = start(&io, &mut j, &client, &restored, Stage::General);
    j.alias(&restored_session, "$RESTORED_SESSION");
    io.handle()
        .block_on(j.call(
            &client,
            Request::ArchiveWorkstream {
                id: restored.clone(),
                skip_scripts: true,
            },
        ))
        .expect("archive_workstream");
    {
        let id = restored.clone();
        shell.nav(move |n, window, cx| n.restore_workstream(&id, None, window, cx));
    }
    let (reopened, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(restored)
            && tab_title(d, &restored_session).is_some()
    });
    j.guard(
        "its one tab is the restored session's, reading General, its stage's label",
        reopened && tab_set(&d) == [(Some(restored_session.clone()), "General".into())],
        json!({ "tabs": tab_set(&d) }),
    );

    j.step(
        "a workstream first opened from the sidebar shows its default Agent tab, not the session the user started",
    );
    let adopted = workstream(&io, &mut j, &client, &project, "Adopted");
    j.alias(&adopted, "$ADOPTED");
    let adopted_session = start(&io, &mut j, &client, &adopted, Stage::Implement);
    j.alias(&adopted_session, "$ADOPTED_SESSION");
    let row = format!("workstreams:{adopted}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &row));
    let clicked = listed && shell.click(&row);
    let (seeded, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(adopted) && !tab_set(d).is_empty()
    });
    j.guard(
        "its tabs are only the default Agent tab",
        clicked && seeded && tab_set(&d) == [agent_tab()],
        json!({ "tabs": tab_set(&d) }),
    );

    j.step("sending in the Lead's workstream tab follows the new engine");
    io.handle()
        .block_on(client.set_lead_harness(project.clone(), Some(Harness::Codex)))
        .unwrap();
    shell.nav(|nav, _, cx| {
        nav.go(
            hyprlayer_desktop::navigation::Route::workstream(&project, &own),
            cx,
        );
        nav.select_agent_tab(&own, &lead_session, "Lead Engineer", cx);
    });
    let (input, _) = shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.click("composer:input");
    shell.type_text("E2E_CHAT_HANDOFF");
    shell.key("enter");
    let (followed, _) = shell.wait(LEAD_START, |d| {
        d["shell"]["route"]["workstream"] == json!(own)
            && d["shell"]["controls"]["harness"] == json!("codex")
    });
    let successor = io
        .handle()
        .block_on(client.list_leads())
        .unwrap()
        .into_iter()
        .find(|lead| lead.project_path == project)
        .unwrap()
        .session_id
        .unwrap();
    assert_ne!(lead_session, successor);
    let delivered = io.handle().block_on(client.get_session_log(successor.clone())).unwrap()
        .iter().filter(|entry| matches!(&entry.event, SessionEvent::UserMessage { text, .. } if text.contains("E2E_CHAT_HANDOFF"))).count();
    j.guard(
        "the successor opens in the same workstream and gets one message",
        input && followed && delivered == 1,
        json!({"followed": followed, "turns": delivered}),
    );
    shell.nav(|nav, _, cx| nav.select_agent_tab(&own, &lead_session, "Lead Engineer", cx));
    let (told, _) = shell.wait(SETTLE, |d| painted(d, "lead-replaced:open"));
    let opened = told && shell.click("lead-replaced:open");
    let (back, d) = shell.wait(SETTLE, |d| {
        !painted(d, "lead-replaced:open") && d["shell"]["controls"]["harness"] == json!("codex")
    });
    j.guard(
        "the replaced Lead's tab says so and opens the current Lead",
        told && opened && back,
        json!({ "told": told, "harness": d["shell"]["controls"]["harness"] }),
    );
    let lead_session = io.handle().block_on(async {
        client
            .set_lead_harness(project.clone(), Some(Harness::Claude))
            .await
            .unwrap();
        client
            .message_lead(project.clone(), "E2E_BACK_TO_CLAUDE".into())
            .await
            .unwrap()
    });

    j.step("a Lead turn that auto-compacts and ends past 60% full shows one Context compacted line, its reply and no handoff banner");
    goal_stub::control_for(&sandbox, &lead_session, "script", &auto_compaction());
    goal_stub::control_for(&sandbox, &lead_session, "usage", "130000 200000");
    shell.nav(|nav, _, cx| {
        nav.go(
            hyprlayer_desktop::navigation::Route::workstream(&project, &own),
            cx,
        );
        nav.select_agent_tab(&own, &lead_session, "Lead Engineer", cx);
    });
    let at_rest = |d: &Value| {
        let s = &d["session"];
        s["id"] == lead_session.as_str() && s["link"] == "attached" && s["streaming"] == false
    };
    let (ready, _) = shell.wait(LEAD_START, |d| at_rest(d) && painted(d, "composer:input"));
    shell.click("composer:input");
    shell.type_text("E2E_COMPACT");
    shell.key("enter");
    let rows = |d: &Value| -> Vec<(String, String)> {
        (d["session"]["rows"].as_array().into_iter().flatten())
            .map(|r| (text(r, "/kind"), text(r, "/text")))
            .collect()
    };
    let after_prompt = |d: &Value| -> Vec<(String, String)> {
        let rows = rows(d);
        let sent = rows.iter().rposition(|(_, t)| t.starts_with("E2E_COMPACT"));
        sent.map_or_else(Vec::new, |at| rows[at + 1..].to_vec())
    };
    let (answered, d) = shell.wait(LEAD_START, |d| {
        at_rest(d) && after_prompt(d).iter().any(|(kind, _)| kind == "assistant")
    });
    let full = io
        .handle()
        .block_on(client.get_session_log(lead_session.clone()))
        .unwrap()
        .iter()
        .any(|entry| {
            matches!(
                entry.event,
                SessionEvent::Usage { context_tokens, .. } if context_tokens >= 130_000
            )
        });
    shell.next_frames(4);
    let d = if answered { shell.dump() } else { d };
    let turn = after_prompt(&d);
    let compacted: Vec<&(String, String)> =
        turn.iter().filter(|(kind, _)| kind == "compact").collect();
    j.guard(
        "one collapsed compaction line, the reply after it, and no banner on the Lead's composer",
        ready
            && answered
            && full
            && compacted.len() == 1
            && compacted[0].1 == "Context compacted · 167.0k before"
            && !painted(&d, "handoff:banner")
            && d["session"]["composer"]["handoff"].is_null(),
        json!({ "turn": turn, "full": full, "handoff": d["session"]["composer"]["handoff"] }),
    );
    goal_stub::control_for(&sandbox, &lead_session, "script", "");
    goal_stub::control_for(&sandbox, &lead_session, "usage", "");

    j.step("the Lead waiting on a question about nothing on the board shows as its own card in Waiting");
    goal_stub::control(&sandbox, "ask-question", "");
    let row = format!("projects-lead:{project}");
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_ASK");
    shell.key("enter");
    // The send opens the dock, which is minimized to show the board again.
    let (asked, _) = shell.wait(SETTLE, |d| lead(d)["dock"] == "open");
    shell.click("lead-dock-minimize");
    let (carded, d) = shell.wait(SETTLE, |d| {
        lead(d)["dock"] == "closed" && painted(d, "lead-card")
    });
    j.guard(
        "Waiting holds the Lead's card with its question and answer below, and no column holds the Lead's workstream",
        asked
            && carded
            && d["shell"]["board"]["leadCard"]
                == json!({ "line": "Ship it?", "answer": "answer below ↓" })
            && !COLUMNS.iter().any(|c| column(&d, c).contains(&own)),
        json!({ "leadCard": d["shell"]["board"]["leadCard"], "waiting": column(&d, "waiting") }),
    );
    goal_stub::clear(&sandbox, "ask-question");

    j.step("a card whose hooked PTY agent waits on a permission outranks its working session, as `useFleet` folds it");
    let pty_claude = stage_pty_hook_claude(&sandbox, env!("CARGO_BIN_EXE_pty_hook_claude"));
    io.handle()
        .block_on(set_engine(&mut j, &client, "claude-code", &pty_claude, &[]));
    let blocked = workstream(&io, &mut j, &client, &project, "PTY card");
    j.alias(&blocked, "$PTY_CARD");
    let blocked_session = start(&io, &mut j, &client, &blocked, Stage::Implement);
    j.alias(&blocked_session, "$PTY_CARD_SESSION");
    goal_stub::control_for(&sandbox, &blocked_session, "hold", "");
    let sent = io
        .handle()
        .block_on(client.send_user_message(
            blocked_session.clone(),
            "E2E_HOLD".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    // The Adopted step's `listed` shadows the helper.
    let working = self::listed(&mut shell, &blocked_session, true);
    let (asked, terminal) = io.handle().block_on(async {
        let (launched, _events) = launch_pty(&client, &blocked, "claude-code").await;
        let terminal = launched.terminal_id;
        appears(&launch_log(&sandbox, &terminal).join("hooks.log")).await;
        let idle = pty_reads(&client, &terminal, PtyAgentState::Idle).await;
        let wrote = client
            .terminal_write(terminal.clone(), keystrokes("ask\r"))
            .await
            .is_ok();
        let waits = pty_reads(&client, &terminal, PtyAgentState::AwaitingPermission).await;
        (idle && wrote && waits, terminal)
    });
    j.alias(&terminal, "$PTY_CARD_AGENT");
    let card_key = format!("card:{blocked}");
    let (waiting, d) = shell.wait(SETTLE, |d| column(d, "waiting").contains(&blocked));
    j.guard(
        "its card sits in Waiting, as `PipelineBoard` reads the PTY's needs-you",
        sent && working && asked && waiting,
        json!({ "waiting": column(&d, "waiting").contains(&blocked), "implementing": column(&d, "implementing").contains(&blocked) }),
    );
    let row_dot = |d: &Value| d["shell"]["rowActivity"][blocked.as_str()].clone();
    let (dotted, dot) = shell.wait(SETTLE, |d| row_dot(d) == "needs-you");
    j.guard(
        "its sidebar row's dot shows the PTY's needs-you, as `useServerActivity` folds it",
        dotted,
        json!({ "dot": row_dot(&dot) }),
    );
    let clicked = painted(&d, &card_key) && shell.click(&card_key);
    let (opened, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(blocked) && !tab_set(d).is_empty()
    });
    // A session tab would land with the route; frames after it would carry one.
    shell.next_frames(4);
    let d = shell.dump();
    j.guard(
        "the card opens no tab for the working session, as `openSession` gets no sessionId from a PTY's activity",
        clicked && opened && tab_title(&d, &blocked_session).is_none(),
        json!({ "sessionTab": tab_title(&d, &blocked_session) }),
    );
    std::fs::write(sandbox.root.join("goal-control").join("release"), "")
        .expect("release the turn");

    j.step("a workstream first opened with an agent-spawned PTY running opens on that PTY's tab, attached, as `adoptSpawned` does");
    let spawned_ws = workstream(&io, &mut j, &client, &project, "Spawned PTY");
    j.alias(&spawned_ws, "$SPAWNED_WS");
    let spawned = io.handle().block_on(async {
        update_settings(&mut j, &client, |s| s.multiplexer.enabled = true).await;
        let token =
            || !env_var(&agent_env(&sandbox, &lead_session), "HYPRLAYER_AGENT_TOKEN").is_empty();
        eventually(SETTLE, token).await;
        let mut mcp = McpDriver::start(&agent_env(&sandbox, &lead_session), false);
        mcp.initialize("2025-06-18").await;
        let args =
            json!({ "prompt": "E2E_SPAWNED", "title": "Spawned", "workstream_id": spawned_ws });
        let reply: Value = serde_json::from_str(&tool_text(&mcp.call("spawn_agent", args).await))
            .unwrap_or_default();
        reply["terminalId"].as_str().unwrap_or_default().to_string()
    });
    j.alias(&spawned, "$SPAWNED_PTY");
    let attach = format!("attach@{spawned}");
    let spawned_row = format!("workstreams:{spawned_ws}");
    let (rowed, _) = shell.wait(SETTLE, |d| painted(d, &spawned_row));
    let clicked = !spawned.is_empty() && rowed && shell.click(&spawned_row);
    let (attached, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(spawned_ws)
            && tab_set(d)
                .iter()
                .any(|(key, _)| key.as_deref() == Some(attach.as_str()))
    });
    let keys: Vec<Option<String>> = tab_set(&d).into_iter().map(|(key, _)| key).collect();
    let agents = io
        .handle()
        .block_on(client.list_pty_agents(Some(spawned_ws.clone())))
        .map(|list| list.len())
        .unwrap_or_default();
    j.guard(
        "its one tab attaches the spawned PTY, and no second agent launches",
        clicked && attached && keys == [Some(attach.clone())] && agents == 1,
        json!({ "keys": keys.len(), "attached": attached, "agents": agents }),
    );

    j.step("the Lead's chat lists the agent it spawned in the composer's drawer, and its row opens that agent");
    let spawned_row = |drawer: &Value| {
        drawer["rows"].as_array().into_iter().flatten().any(|r| {
            r["harness"] == "claude-code" && r["workstream"] == "Spawned PTY" && r["ask"].is_null()
        })
    };
    shell.nav(|nav, _, cx| {
        nav.go(
            hyprlayer_desktop::navigation::Route::workstream(&project, &own),
            cx,
        );
        nav.select_agent_tab(&own, &lead_session, "Lead Engineer", cx);
    });
    let working = io.handle().block_on(async {
        let wrote = client
            .terminal_write(spawned.clone(), keystrokes("\rhold\r"))
            .await
            .is_ok();
        wrote && pty_reads(&client, &spawned, PtyAgentState::Working).await
    });
    let drawer = |d: &Value| d["session"]["composer"]["drawer"].clone();
    let (listed, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == lead_session.as_str()
            && spawned_row(&drawer(d))
            && painted(d, "drawer:strip")
    });
    j.guard(
        "the Lead's tab shows a drawer strip with its spawned PTY, by engine and workstream",
        working && listed && drawer(&d)["agents"] == "1 agent",
        json!({ "working": working, "drawer": drawer(&d) }),
    );
    let expanded =
        shell.click("drawer:strip") && shell.wait(SETTLE, |d| painted(d, "drawer:row:0")).0;
    let picked = expanded && shell.click("drawer:row:0");
    let (opened, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(spawned_ws)
            && tab_set(d)
                .iter()
                .any(|(key, _)| key.as_deref() == Some(attach.as_str()))
    });
    j.guard(
        "its row opens the spawned PTY's tab in its workstream",
        picked && opened,
        json!({ "expanded": expanded, "workstream": d["shell"]["route"]["workstream"] == json!(spawned_ws) }),
    );
    let row = format!("projects-lead:{project}");
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    shell.click("lead-dock-expand");
    let (docked, d) = shell.wait(SETTLE, |d| {
        lead(d)["dock"] == "open" && spawned_row(&lead(d)["drawer"])
    });
    j.guard(
        "the Lead dock's chat carries the same drawer",
        docked,
        json!({ "drawer": lead(&d)["drawer"] }),
    );
    shell.click("lead-dock-minimize");

    j.step("the Agents table's NOW reads as the chat's live row does, on one line, for a chat and for a terminal");
    let tools = sandbox.fixture_repo("tools", &[("README.md", "# tools\n")]);
    let tools = io
        .handle()
        .block_on(j.call(
            &client,
            Request::ImportProject {
                path: sandbox.as_given(&tools).display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        ))
        .expect("import_project");
    let tools = text(&tools, "/path");
    let chat_ws = workstream(&io, &mut j, &client, &tools, "Now chat");
    let ask_ws = workstream(&io, &mut j, &client, &tools, "Now ask");
    let q_ws = workstream(&io, &mut j, &client, &tools, "Now question");
    let bg_ws = workstream(&io, &mut j, &client, &tools, "Now background");
    let pty_ws = workstream(&io, &mut j, &client, &tools, "Now terminal");
    j.alias(&chat_ws, "$NOW_CHAT_WS");
    j.alias(&ask_ws, "$NOW_ASK_WS");
    j.alias(&q_ws, "$NOW_Q_WS");
    j.alias(&bg_ws, "$NOW_BG_WS");
    j.alias(&pty_ws, "$NOW_PTY_WS");
    let chat = start(&io, &mut j, &client, &chat_ws, Stage::Implement);
    let ask = start(&io, &mut j, &client, &ask_ws, Stage::Implement);
    let question = start(&io, &mut j, &client, &q_ws, Stage::Implement);
    let bg = start(&io, &mut j, &client, &bg_ws, Stage::Implement);
    j.alias(&chat, "$NOW_CHAT");
    j.alias(&ask, "$NOW_ASK");
    j.alias(&question, "$NOW_Q");
    j.alias(&bg, "$NOW_BG");
    // WHY: a script staged while the first turn runs plays there, and the next message clears NOW.
    let started = [&chat, &ask].map(|session| self::listed(&mut shell, session, false));
    assert_eq!(started, [true, true], "both first turns end");
    let calls: Vec<String> = (0..4)
        .map(|i| {
            tool_call(
                i,
                "Bash",
                json!({ "command": format!("cargo build -p E2E_RAW_{i}\necho done > out") }),
            )
        })
        .chain([tool_call(
            4,
            "Read",
            json!({ "file_path": "/E2E_RAW/README.md" }),
        )])
        .collect();
    goal_stub::control_for(&sandbox, &chat, "script", &calls.join("\n"));
    goal_stub::control_for(&sandbox, &chat, "script-hold", "");
    let wants = json!({
        "type": "control_request",
        "request_id": "perm-now",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "WebFetch",
            "input": { "url": "https://e2e.invalid/first\n\nsecond line" },
        },
    });
    goal_stub::control_for(&sandbox, &ask, "script", &wants.to_string());
    goal_stub::control_for(&sandbox, &ask, "script-hold", "");
    goal_stub::control_for(&sandbox, &question, "ask-question", "");
    goal_stub::control_for(
        &sandbox,
        &question,
        "questions",
        r#"[{"question":"Which database?\nUse the primary","header":"DB","multiSelect":false,"options":[{"label":"Postgres","description":"primary"}]}]"#,
    );
    let bg_script = concat!(
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu-bg","name":"Agent","input":{"description":"Run background check","prompt":"check","subagent_type":"Explore","run_in_background":true}}]},"session_id":"{sid}"}"#,
        "\n",
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu-bg","content":"Task ID: bg-1\nAgent launched in background.","is_error":false}]},"session_id":"{sid}"}"#,
        "\n",
        r#"{"type":"system","subtype":"task_started","task_id":"bg-1","tool_use_id":"toolu-bg","description":"Run background check","session_id":"{sid}"}"#,
    );
    goal_stub::control_for(&sandbox, &bg, "script", bg_script);
    let (terminal, agy) = io.handle().block_on(async {
        for session in [&chat, &ask, &question, &bg] {
            client
                .send_user_message(
                    session.clone(),
                    "E2E_NOW".into(),
                    Vec::new(),
                    None,
                    None,
                    None,
                )
                .await
                .expect("send_user_message");
        }
        set_engine(&mut j, &client, "antigravity", &pty_claude, &[]).await;
        let (claude, _claude_events) = launch_pty(&client, &pty_ws, "claude-code").await;
        let (agy, _agy_events) = launch_pty(&client, &pty_ws, "antigravity").await;
        pty_reads(&client, &claude.terminal_id, PtyAgentState::Idle).await;
        let type_into = async |terminal: &str, line: String| {
            client
                .terminal_write(terminal.to_string(), keystrokes(&format!("{line}\r")))
                .await
                .expect("terminal_write");
        };
        let call = |name: &str, input: Value| {
            format!("call {}", json!({ "tool_name": name, "tool_input": input }))
        };
        for line in [
            "hold".to_string(),
            call("Edit", json!({ "file_path": "/E2E_RAW/lib.rs" })),
            call("Bash", json!({ "command": "cargo test E2E_RAW" })),
            call("Bash", json!({ "command": "git push E2E_RAW" })),
            call("Grep", json!({ "pattern": "E2E_RAW" })),
            call(
                "mcp__quarterly_planning_and_forecasting__find",
                json!({ "query": "E2E_RAW" }),
            ),
            call(
                "mcp__engineering_incident_history_archive__find",
                json!({ "query": "E2E_RAW" }),
            ),
        ] {
            type_into(&claude.terminal_id, line).await;
        }
        let agy_call = |name: &str, args: Value| {
            format!(
                "face antigravity PreToolUse {}",
                json!({ "conversationId": "e2e-agy", "toolCall": { "name": name, "args": args } })
            )
        };
        for line in [
            format!(
                "face antigravity PreInvocation {}",
                json!({ "conversationId": "e2e-agy", "invocationNum": 0 })
            ),
            agy_call("run_command", json!({ "CommandLine": "npm run E2E_RAW" })),
            agy_call("view_file", json!({ "AbsolutePath": "/E2E_RAW/main.ts" })),
        ] {
            type_into(&agy.terminal_id, line).await;
        }
        (claude.terminal_id, agy.terminal_id)
    });
    j.alias(&terminal, "$NOW_TERMINAL");
    j.alias(&agy, "$NOW_AGY");
    for (ws, session) in [
        (&ask_ws, &ask),
        (&q_ws, &question),
        (&bg_ws, &bg),
        (&chat_ws, &chat),
    ] {
        shell.nav(|nav, _, cx| {
            nav.go(
                hyprlayer_desktop::navigation::Route::workstream(&tools, ws),
                cx,
            );
            nav.select_agent_tab(ws, session, "Now", cx);
        });
        shell.wait(SETTLE, |d| {
            d["session"]["id"] == session.as_str() && d["session"]["link"] == "attached"
        });
    }
    let live = |d: &Value| {
        (d["session"]["rows"].as_array().into_iter().flatten())
            .rfind(|r| r["kind"] == "group")
            .map(|r| text(r, "/text"))
            .unwrap_or_default()
    };
    let summary = "Running 4 shell commands, reading 1 file…";
    let (_, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == chat.as_str() && live(d).starts_with(summary)
    });
    let chat_row = live(&d);
    shell.nav(|nav, _, cx| nav.go(hyprlayer_desktop::navigation::Route::project(&tools), cx));
    shell.wait(SETTLE, |d| painted(d, "board-view-table"));
    shell.click("board-view-table");
    shell.wait(SETTLE, |d| painted(d, "table-rows-agents"));
    shell.click("table-rows-agents");
    let expected = [
        (&chat, summary),
        (&ask, "Fetch · https://e2e.invalid/first second line"),
        (&question, "Which database? Use the primary"),
        (
            &terminal,
            "Running 2 shell commands, searching for 1 pattern, calling quarterly_planning_and_forecasting, calling engineering_incident_history_archive…",
        ),
        (&agy, "Running 1 shell command, reading 1 file…"),
    ];
    let (read, d) = shell.wait(SETTLE, |d| {
        (expected.iter()).all(|(key, now)| table_row(d, key)["now"] == *now)
            && table_row(d, &bg)["state"] == "Background"
    });
    let shown: serde_json::Map<String, Value> = (expected.iter().map(|(key, _)| *key))
        .chain(std::iter::once(&bg))
        .map(|key| (key.to_string(), table_row(&d, key).clone()))
        .collect();
    j.guard(
        "each row counts its turn's actions in the chat's words, open questions show their text, background tasks read Background, and Antigravity shows its mark",
        read && chat_row.starts_with(summary)
            && table_row(&d, &bg)["state"] == "Background"
            && table_row(&d, &agy)["brand"] == "Antigravity",
        json!({ "chat": chat_row, "table": shown }),
    );

    j.step("the table's columns fill any width under their headings, and every row stays one line");
    let keys: Vec<&str> = expected.iter().map(|(key, _)| key.as_str()).collect();
    let details = |shell: &mut Shell, open: bool| {
        if painted(&shell.dump(), "table-detail-close") != open {
            shell.click("table-details");
        }
    };
    let mut fits = serde_json::Map::new();
    let mut spread = Vec::new();
    for (name, width, height, zooms, open) in [
        ("wide", 2560.0, 1400.0, 0, false),
        ("wide, detail open", 2560.0, 1400.0, 0, true),
        ("middle", 1440.0, 900.0, 0, false),
        ("smallest", 1180.0, 620.0, 0, false),
        ("smallest, detail open", 1180.0, 620.0, 0, true),
        ("largest text", 1180.0, 1400.0, 4, false),
    ] {
        shell.resize(width, height);
        for _ in 0..zooms {
            shell.chord("view.zoomIn");
        }
        details(&mut shell, open);
        let fit = table_fit(&mut shell, &keys);
        shell.chord("view.zoomReset");
        spread.push((fit.workstream, fit.now));
        fits.insert(
            name.into(),
            json!({ "oneLine": fit.one_line, "linedUp": fit.lined_up, "fullWidth": fit.full_width || zooms > 0 }),
        );
    }
    let grew = spread[0].0 > spread[2].0 * 1.5 && spread[0].1 > spread[2].1 * 1.5;
    let shared = spread
        .iter()
        .all(|(workstream, now)| *workstream > now * 0.5);
    j.guard(
        "from 2560 to 1180 wide and at the largest text",
        grew && shared
            && fits.values().all(|fit| {
                fit["oneLine"] == true && fit["linedUp"] == true && fit["fullWidth"] == true
            }),
        json!({ "fits": fits, "grew": grew, "shared": shared }),
    );

    j.step("at 1180 wide and the largest text, the board's header still names the project and the Lead");
    let heading = |shell: &mut Shell| {
        ["board-title", "lead-chip", "board-new"]
            .map(|id| (shell.bounds_of(id)).map_or(0.0, |b| f32::from(b.size.width)))
    };
    shell.resize(1920.0, 900.0);
    let normal = heading(&mut shell);
    shell.resize(1180.0, 900.0);
    for _ in 0..4 {
        shell.chord("view.zoomIn");
    }
    let largest = heading(&mut shell);
    let edge = shell.bounds().size.width;
    let inside = (shell.bounds_of("board-new")).is_some_and(|b| b.right() <= edge);
    shell.chord("view.zoomReset");
    let zoomed = largest[2] / normal[2];
    let whole = zoomed > 1.2
        && (normal.iter().zip(&largest))
            .all(|(normal, largest)| *normal > 0.0 && *largest >= normal * zoomed * 0.98);
    j.guard(
        "both grow as much as New worktree does, not cut short, and it stays in the window",
        whole && inside,
        json!({ "whole": whole, "inside": inside }),
    );
    std::fs::write(sandbox.root.join("goal-control").join("release"), "")
        .expect("release the turn");

    j.step("Clear keeps model, effort and permission mode for an adopted Codex session opened from the sessions list");
    let codex_ws = workstream(&io, &mut j, &client, &tools, "Adopted codex");
    j.alias(&codex_ws, "$ADOPTED_CODEX_WS");
    let adopted_codex = io.handle().block_on(async {
        let (session, _, stream, events) = client
            .start_stage_session_stream(
                codex_ws.clone(),
                Stage::General,
                "E2E_ADOPTED_CODEX".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Codex),
                    model: Some("stub-model".into()),
                    effort: Some("low".into()),
                    permission_mode: Some(PermissionMode::AcceptEdits),
                    ..StreamStartOpts::default()
                },
            )
            .await
            .expect("start adopted codex");
        client
            .launch_and_converse(session.id.clone())
            .await
            .expect("launch adopted codex");
        let _ = client.cancel_stream(stream).await;
        drop(events);
        session.id
    });
    j.alias(&adopted_codex, "$ADOPTED_CODEX");
    let settled = self::listed(&mut shell, &adopted_codex, false);
    shell.nav(|nav, _, cx| {
        nav.go(
            hyprlayer_desktop::navigation::Route::workstream(&tools, &codex_ws),
            cx,
        );
    });
    let codex_row = format!("sessions:{adopted_codex}");
    let codex_opened = shell.wait(SETTLE, |d| painted(d, "status-sessions")).0
        && shell.click("status-sessions")
        && shell.wait(SETTLE, |d| painted(d, &codex_row)).0
        && shell.click(&codex_row);
    let (codex_attached, _) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == json!(adopted_codex)
            && d["session"]["link"] == json!("attached")
            && d["shell"]["controls"]["harness"] == json!("codex")
            && d["shell"]["controls"]["model"]["active"] == json!("codex:stub-model")
            && d["shell"]["controls"]["effort"]["active"] == json!("low")
            && d["shell"]["controls"]["permission"]["mode"] == json!("acceptEdits")
    });
    shell.fill("composer:input", "/clear");
    shell.click("composer:send");
    let (codex_confirm, _) = shell.wait(SETTLE, |d| painted(d, "clear-context-confirm"));
    let codex_confirmed = !codex_confirm || shell.click("clear-context-confirm");
    let (codex_unbound, d_codex_unbound) = shell.wait(SETTLE, |d| {
        d["session"].is_null() && painted(d, "composer:input")
    });
    let codex_unbound_kept = d_codex_unbound["shell"]["controls"]["harness"] == json!("codex")
        && d_codex_unbound["shell"]["controls"]["model"]["active"] == json!("codex:stub-model")
        && d_codex_unbound["shell"]["controls"]["effort"]["active"] == json!("low")
        && d_codex_unbound["shell"]["controls"]["permission"]["mode"] == json!("acceptEdits");
    shell.fill("composer:input", "E2E_AFTER_CLEAR_CODEX");
    shell.click("composer:send");
    let (codex_restarted, d_codex_after) = shell.wait(LEAD_START, |d| {
        d["session"]["link"] == json!("attached")
            && d["session"]["id"]
                .as_str()
                .is_some_and(|id| !id.is_empty() && id != adopted_codex)
            && d["session"]["rows"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["kind"] == "assistant"
                        && r["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("codex lead heard"))
                })
            })
    });
    let codex_after_id = text(&d_codex_after, "/session/id");
    let codex_after_row = io
        .handle()
        .block_on(client.list_sessions(codex_ws.clone()))
        .ok()
        .and_then(|rows| rows.into_iter().find(|r| r.id == codex_after_id));
    j.guard(
        "/clear on an adopted Codex chat keeps harness, model, effort and permission mode",
        settled
            && codex_opened
            && codex_attached
            && codex_confirmed
            && codex_unbound
            && codex_unbound_kept
            && codex_restarted
            && codex_after_row.as_ref().is_some_and(|r| {
                r.harness == Harness::Codex
                    && r.model.as_deref() == Some("stub-model")
                    && r.effort.as_deref() == Some("low")
                    && r.requested_permission_mode == Some(PermissionMode::AcceptEdits)
            }),
        json!({
            "unboundKept": codex_unbound_kept,
            "after": codex_after_row.as_ref().map(|r| json!({
                "harness": r.harness.as_str(),
                "model": r.model,
                "effort": r.effort,
                "permission": r.requested_permission_mode,
            })),
        }),
    );

    j.step("after a refused codex Lead is replaced by a Claude Lead that answers, the sidebar Lead row follows the Claude Lead");
    io.handle()
        .block_on(client.set_lead_harness(tools.clone(), Some(Harness::Codex)))
        .expect("set codex lead on tools");
    hyprlayer_e2e::codex_lead_stub::distrust_hooks(&sandbox);
    let tools_lead_row = format!("projects-lead:{tools}");
    shell.wait(SETTLE, |d| painted(d, &tools_lead_row));
    shell.click(&tools_lead_row);
    let (tools_docked, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"] == json!(tools) && painted(d, "lead-dock")
    });
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_CODEX_REFUSE");
    shell.key("enter");
    let (codex_refused, _) = shell.wait(LEAD_START, |d| {
        lead(d)["sending"] == json!(false) && !lead(d)["error"].is_null()
    });
    let tools_lead_ws = io
        .handle()
        .block_on(client.list_leads())
        .expect("list_leads")
        .into_iter()
        .find(|l| l.project_path == tools)
        .and_then(|l| l.workstream_id)
        .unwrap_or_default();
    j.alias(&tools_lead_ws, "$TOOLS_LEAD_WS");
    let lead_activity = |d: &Value| d["shell"]["rowActivity"][tools_lead_ws.as_str()].clone();
    let (marked_failed, _) = shell.wait(SETTLE, |d| lead_activity(d) == json!("error"));
    let _ = std::fs::remove_file(sandbox.root.join("codex-control").join("distrust"));
    io.handle()
        .block_on(client.set_lead_harness(tools.clone(), Some(Harness::Claude)))
        .expect("set claude lead on tools");
    shell.wait(SETTLE, |d| lead(d)["harness"] == json!("claude"));
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.key("enter");
    let (claude_answered, d_after_handoff) = shell.wait(LEAD_START, |d| {
        lead(d)["harness"] == json!("claude")
            && text(lead(d), "/reply").contains("counter is 1")
            && lead_activity(d) != json!("error")
    });
    let after_activity = lead_activity(&d_after_handoff);
    j.guard(
        "the sidebar Lead row shows error on the refused codex Lead, then follows the answering Claude Lead",
        tools_docked
            && codex_refused
            && !tools_lead_ws.is_empty()
            && marked_failed
            && claude_answered
            && after_activity == json!("review"),
        json!({
            "failedBefore": marked_failed,
            "activityAfter": after_activity,
        }),
    );

    let bystander = start(&io, &mut j, &client, &tools_lead_ws, Stage::General);
    j.alias(&bystander, "$TOOLS_BYSTANDER");
    let bystander_settled = self::listed(&mut shell, &bystander, false);
    goal_stub::control_for(&sandbox, &bystander, "ask", "");
    let bystander_sent = io
        .handle()
        .block_on(client.send_user_message(
            bystander.clone(),
            "E2E_BYSTANDER_ASK".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let bystander_awaiting = io.handle().block_on(async {
        let deadline = Instant::now() + SETTLE;
        while Instant::now() < deadline {
            let awaiting = client
                .list_active_sessions()
                .await
                .unwrap_or_default()
                .into_iter()
                .any(|a| {
                    a.session.id == bystander
                        && matches!(
                            a.session.state,
                            hyprlayer_core::models::SessionState::AwaitingPermission
                                | hyprlayer_core::models::SessionState::AwaitingQuestion
                        )
                });
            if awaiting {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    });
    let (bystander_shown, d_bystander) = shell.wait(Duration::from_secs(5), |d| {
        lead_activity(d) == json!("needs-you")
    });
    let _ = io.handle().block_on(client.kill_session(bystander));
    j.guard(
        "a non-Lead session asking in the Lead's workstream still shows on the Lead row after replacement",
        bystander_settled && bystander_sent && bystander_awaiting && bystander_shown,
        json!({
            "awaiting": bystander_awaiting,
            "activity": lead_activity(&d_bystander),
        }),
    );

    j.step(
        "the Lead's tab shows no task list, ignores toggle-tasks, and bounds its panel at a short height",
    );
    let tools_lead_session = io
        .handle()
        .block_on(client.list_leads())
        .expect("list_leads")
        .into_iter()
        .find(|l| l.project_path == tools)
        .and_then(|l| l.session_id)
        .expect("tools lead session");
    j.alias(&tools_lead_session, "$TOOLS_LEAD_SESSION");
    let many_tasks = |count: usize| -> String {
        let todos: Vec<Value> = (1..=count)
            .map(|i| {
                let status = if i <= count - 3 {
                    "completed"
                } else if i == count - 2 {
                    "in_progress"
                } else {
                    "pending"
                };
                json!({
                    "content": format!("Task {i} for layout check"),
                    "status": status,
                    "activeForm": format!("Working on task {i}"),
                })
            })
            .collect();
        tool_call(0, "TodoWrite", json!({ "todos": todos }))
    };
    for i in 1..=6 {
        let _ = io.handle().block_on(client.add_lead_queue_item(
            tools.clone(),
            format!("Queued layout {i}"),
            format!("Summary for queued layout {i}"),
        ));
    }
    goal_stub::control_for(&sandbox, &tools_lead_session, "script", &many_tasks(12));
    let lead_task_sent = io
        .handle()
        .block_on(client.send_user_message(
            tools_lead_session.clone(),
            "E2E_LEAD_TASKS".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    shell.resize(1180.0, 620.0);
    shell.nav(|nav, _, cx| {
        nav.go(
            hyprlayer_desktop::navigation::Route::workstream(&tools, &tools_lead_ws),
            cx,
        );
        nav.select_agent_tab(&tools_lead_ws, &tools_lead_session, "Lead Engineer", cx);
    });
    let (lead_ready, _) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == tools_lead_session.as_str()
            && d["session"]["tasks"]
                .as_array()
                .is_some_and(|t| t.len() == 12)
            && painted(d, "lead-panel-queue")
    });
    shell.next_frames(4);
    let d_lead = shell.dump();
    let lead_no_tasks = !painted(&d_lead, "tasks:panel") && !painted(&d_lead, "tasks:header");
    let collapsed_before = d_lead["session"]["tasksCollapsed"].as_bool();
    shell.click("composer:input");
    shell.chord("session.togglePlan");
    shell.next_frames(2);
    let collapsed_after = shell.dump()["session"]["tasksCollapsed"].as_bool();
    let aside_bounds = shell.bounds_of("changes");
    let lead_sections = [
        "lead-panel-queue",
        "lead-panel-running",
        "lead-panel-stats",
        "lead-panel-host",
        "lead-host",
    ];
    let lead_contained = aside_bounds.is_some_and(|aside| {
        lead_sections
            .iter()
            .filter_map(|id| shell.bounds_of(id))
            .all(|b| f32::from(b.bottom()) <= f32::from(aside.bottom()) + 0.5)
    });
    let scrolled_host = aside_bounds.is_some_and(|aside| {
        let mid = gpui::Point::new(
            gpui::px((f32::from(aside.left()) + f32::from(aside.right())) * 0.5),
            gpui::px((f32::from(aside.top()) + f32::from(aside.bottom())) * 0.5),
        );
        for _ in 0..8 {
            shell.scroll(mid, -6.0);
        }
        shell.bounds_of("lead-host").is_some_and(|b| {
            f32::from(b.top()) >= f32::from(aside.top()) - 0.5
                && f32::from(b.bottom()) <= f32::from(aside.bottom()) + 0.5
        })
    });
    j.guard(
        "the Lead's tab omits TASKS, ignores session.togglePlan, clips inside the aside, and scrolls to Host",
        lead_task_sent
            && lead_ready
            && lead_no_tasks
            && collapsed_before == Some(false)
            && collapsed_after == Some(false)
            && lead_contained
            && scrolled_host,
        json!({
            "noTasks": lead_no_tasks,
            "collapsedBefore": collapsed_before,
            "collapsedAfter": collapsed_after,
            "contained": lead_contained,
            "scrolledHost": scrolled_host,
        }),
    );
    goal_stub::control_for(&sandbox, &tools_lead_session, "script", "");

    j.step("a non-Lead session keeps its expanded task list at a short height with no panel content over the task header");
    let board_view = io
        .handle()
        .block_on(client.list_workstreams(project.clone(), false))
        .expect("list_workstreams")
        .into_iter()
        .find(|w| w.item.id == board)
        .expect("board workstream");
    let board_wt = std::path::PathBuf::from(&board_view.item.worktree_path);
    for i in 0..20 {
        std::fs::write(board_wt.join(format!("extra_{i:02}.txt")), format!("{i}\n"))
            .expect("write extra file");
    }
    let worker_session = start(&io, &mut j, &client, &board, Stage::Implement);
    j.alias(&worker_session, "$BOARD_TASKS_SESSION");
    let worker_idle = self::listed(&mut shell, &worker_session, false);
    goal_stub::control_for(&sandbox, &worker_session, "script", &many_tasks(12));
    let worker_sent = io
        .handle()
        .block_on(client.send_user_message(
            worker_session.clone(),
            "E2E_BOARD_TASKS".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    shell.nav(|nav, _, cx| {
        nav.go(hyprlayer_desktop::navigation::Route::project(&project), cx);
    });
    if !painted(&shell.dump(), "lead-dock-minimize") {
        shell.wait(SETTLE, |d| painted(d, "lead-dock-expand"));
        shell.click("lead-dock-expand");
    }
    let (lead_left_open, _) = shell.wait(SETTLE, |d| lead(d)["dock"] == "open");
    shell.nav(|nav, _, cx| {
        nav.go(
            hyprlayer_desktop::navigation::Route::workstream(&project, &board),
            cx,
        );
        nav.select_agent_tab(&board, &worker_session, "Worker", cx);
    });
    let (worker_ready, _) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == worker_session.as_str()
            && painted(d, "tasks:panel")
            && painted(d, "tasks:header")
            && painted(d, "tasks:row:0")
            && d["shell"]["changes"]["unstaged"]
                .as_array()
                .is_some_and(|u| u.len() >= 20)
    });
    let upper_clear = |shell: &mut Shell| -> bool {
        let d = shell.dump();
        let Some(header) = shell.bounds_of("tasks:header") else {
            return false;
        };
        let ids: Vec<String> = d["painted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .filter(|id| {
                id != "changes"
                    && id != "changes-resize"
                    && (id.starts_with("changes-")
                        || id.starts_with("change:")
                        || id.starts_with("change-dir:")
                        || id.starts_with("files-"))
            })
            .collect();
        !ids.is_empty()
            && ids.iter().all(|id| {
                shell
                    .bounds_of(id)
                    .is_some_and(|b| f32::from(b.bottom()) <= f32::from(header.top()) + 0.5)
            })
    };
    let changes_clear = upper_clear(&mut shell);
    let files_clicked = shell.click("changes-pane:files");
    let (files_loaded, _) = shell.wait(SETTLE, |d| painted(d, "files-file:extra_00.txt"));
    let files_clear = upper_clear(&mut shell);
    shell.chord("session.togglePlan");
    let (worker_folded, _) = shell.wait(SETTLE, |d| {
        d["session"]["tasksCollapsed"] == json!(true) && !painted(d, "tasks:row:0")
    });
    shell.chord("session.togglePlan");
    let (worker_unfolded, _) = shell.wait(SETTLE, |d| {
        d["session"]["tasksCollapsed"] == json!(false) && painted(d, "tasks:row:0")
    });
    j.guard(
        "Changes and Files stay above tasks:header at 1180x620, and session.togglePlan folds from the Changes panel even with the Lead dock left open",
        lead_left_open
            && worker_idle
            && worker_sent
            && worker_ready
            && changes_clear
            && files_clicked
            && files_loaded
            && files_clear
            && worker_folded
            && worker_unfolded,
        json!({
            "leadLeftOpen": lead_left_open,
            "changesClear": changes_clear,
            "filesClear": files_clear,
            "folded": worker_folded,
            "unfolded": worker_unfolded,
        }),
    );
    goal_stub::control_for(&sandbox, &worker_session, "script", "");

    j.step(
        "the Agents table omits the Lead in both views, keeps a helper agent in the Lead's workstream, and shows when the Lead asks",
    );
    let helper = start(&io, &mut j, &client, &tools_lead_ws, Stage::General);
    j.alias(&helper, "$LEAD_HELPER");
    let helper_settled = self::listed(&mut shell, &helper, false);
    io.handle()
        .block_on(j.call(
            &client,
            Request::SetSessionTitle {
                session_id: helper.clone(),
                title: Some("Lead helper".into()),
            },
        ))
        .expect("set helper title");
    shell.nav(|nav, _, cx| {
        nav.sessions.update(cx, |q, cx| q.invalidate(cx));
        nav.go(hyprlayer_desktop::navigation::Route::project(&tools), cx);
    });
    if painted(&shell.dump(), "lead-dock-minimize") {
        shell.click("lead-dock-minimize");
        shell.wait(SETTLE, |d| lead(d)["dock"] == "closed");
    }
    shell.wait(SETTLE, |d| painted(d, "board-view-table"));
    shell.click("board-view-table");
    shell.wait(SETTLE, |d| painted(d, "table-rows-agents"));
    shell.click("table-rows-agents");
    let (agents_shown, d_agents) = shell.wait(SETTLE, |d| {
        painted(d, &format!("table-row:{helper}")) && painted(d, &format!("table-row:{chat}"))
    });
    let lead_in_agents = painted(&d_agents, &format!("table-row:{tools_lead_session}"))
        || !table_row(&d_agents, &tools_lead_session).is_null();
    let helper_workstream = table_row(&d_agents, &helper)["workstream"].clone();
    let chat_workstream = table_row(&d_agents, &chat)["workstream"].clone();
    if !painted(&shell.dump(), "table-detail-close") {
        shell.click("table-details");
        shell.wait(SETTLE, |d| painted(d, "table-detail-close"));
    }
    shell.click(&format!("table-row:{helper}"));
    let (detail_shown, d_detail) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["tableDetail"]["key"] == json!(helper)
    });
    let detail_workstream = d_detail["shell"]["board"]["tableDetail"]["workstream"].clone();
    let detail_branch = d_detail["shell"]["board"]["tableDetail"]["branch"].clone();
    shell.click("table-rows-workstreams");
    let (ws_shown, d_ws) = shell.wait(SETTLE, |d| painted(d, &format!("table-row:{chat_ws}")));
    let lead_in_ws = painted(&d_ws, &format!("table-row:{tools_lead_ws}"))
        || !table_row(&d_ws, &tools_lead_ws).is_null();

    goal_stub::control_for(&sandbox, &tools_lead_session, "ask-question", "");
    let ask_sent = io
        .handle()
        .block_on(client.send_user_message(
            tools_lead_session.clone(),
            "E2E_TABLE_LEAD_ASK".into(),
            Vec::new(),
            None,
            None,
            None,
        ))
        .is_ok();
    let (asking_visible, d_asking) = shell.wait(SETTLE, |d| {
        lead(d)["question"].is_string()
            && d["shell"]["rowActivity"][tools_lead_ws.as_str()] == json!("needs-you")
            && painted(d, "lead-dock")
    });
    let lead_still_out = !painted(&d_asking, &format!("table-row:{tools_lead_ws}"))
        && table_row(&d_asking, &tools_lead_ws).is_null()
        && table_row(&d_asking, &tools_lead_session).is_null();
    goal_stub::clear(&sandbox, "ask-question");
    let _ = io.handle().block_on(client.kill_session(helper));
    j.guard(
        "neither view lists the Lead, Agents shows the Lead-workstream helper by branch in the table and Detail, and the dock and sidebar show the Lead asking",
        helper_settled
            && agents_shown
            && !lead_in_agents
            && helper_workstream == json!("main")
            && chat_workstream == json!("Now chat")
            && detail_shown
            && detail_workstream == json!("main")
            && detail_branch.is_null()
            && ws_shown
            && !lead_in_ws
            && ask_sent
            && asking_visible
            && lead_still_out,
        json!({
            "leadInAgents": lead_in_agents,
            "helperWorkstream": helper_workstream,
            "chatWorkstream": chat_workstream,
            "detailWorkstream": detail_workstream,
            "detailBranch": detail_branch,
            "leadInWorkstreams": lead_in_ws,
            "askingVisible": asking_visible,
            "leadStillOut": lead_still_out,
        }),
    );

    j.finish();
}
