use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use gpui::Focusable as _;
use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::models::{LeadLaunch, LeadSend};
use hyprlayer_core::settings::LeadPermissionMode;
use hyprlayer_core::{Harness, Session, SessionEvent};
use hyprlayer_desktop::features::session::tab::SessionTab;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::agent_stub::{lines, set_level, update_settings};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::leads::{arrives, count, import, lead_mcp, message_lead, parsed};
use hyprlayer_e2e::{
    Journey, Sandbox, Server, Value, codex_lead_stub, eventually, goal_stub, json, text,
};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(120);
const MEMORY: &str =
    "---\nname: e2e\ndescription: e2e\nmetadata:\n  type: project\n---\n\nE2E_MEMORY\n";
const CONFIRM: &str = "clear-context-confirm";

fn lead(d: &Value) -> &Value {
    &d["shell"]["lead"]
}

fn seated(d: &Value) -> Option<String> {
    lead(d)["session"].as_str().map(str::to_string)
}

fn open_board(shell: &mut Shell, project: &str) -> bool {
    let row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &row)).0
        && shell.click(&row)
        && shell.wait(SETTLE, |d| painted(d, "lead-dock")).0
}

fn ask(shell: &mut Shell, message: &str) {
    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text(message);
    shell.key("enter");
}

fn next_lead(shell: &mut Shell, old: &str) -> String {
    let (_, d) = shell.wait(START, |d| {
        seated(d).is_some_and(|id| id != old) && painted(d, "composer:clear")
    });
    seated(&d).unwrap_or_default()
}

fn open_lead_tab(shell: &mut Shell, project: &str, workstream: &str, session: &str) -> bool {
    shell.nav(|n, _, cx| {
        n.go(Route::workstream(project, workstream), cx);
        n.select_agent_tab(workstream, session, "Lead Engineer", cx);
    });
    let shown = |d: &Value| painted(d, "composer:clear") && live(d, session);
    shell.wait(SETTLE, shown).0
}

fn live(d: &Value, session: &str) -> bool {
    tabs(d).any(|t| t["key"] == session && t["view"]["live"] == true)
}

fn tabs(d: &Value) -> impl Iterator<Item = &Value> {
    (d["shell"]["tabs"]["panes"].as_array().into_iter().flatten())
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
}

fn tab_keys(d: &Value) -> Vec<String> {
    tabs(d)
        .filter_map(|t| t["key"].as_str().map(str::to_string))
        .collect()
}

fn clear(shell: &mut Shell) -> bool {
    shell.click("composer:clear")
        && shell.wait(SETTLE, |d| painted(d, CONFIRM)).0
        && shell.click(CONFIRM)
}

fn cleared(shell: &mut Shell, old: &str) -> bool {
    shell
        .wait(SETTLE, |d| {
            seated(d).is_none() && !tab_keys(d).contains(&old.to_string())
        })
        .0
}

async fn row(c: &RpcClient, workstream: &str, id: &str) -> Session {
    (c.list_sessions(workstream.to_string()).await)
        .expect("list_sessions")
        .into_iter()
        .find(|s| s.id == id)
        .expect("the session is listed")
}

async fn hears(c: &RpcClient, session: &str, part: &str) -> usize {
    (c.get_session_log(session.to_string()).await)
        .expect("get_session_log")
        .iter()
        .filter(
            |e| matches!(&e.event, SessionEvent::UserMessage { text, .. } if text.contains(part)),
        )
        .count()
}

fn resumed(sandbox: &Sandbox, session: &str) -> Vec<bool> {
    goal_stub::launches(sandbox, session)
        .iter()
        .map(|argv| argv.contains("--resume"))
        .collect()
}

#[test]
fn gpui_lead_clear() {
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_LEAD_POST_WAIT_MS", "500");
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(&codex_home).expect("the user's codex home");
    std::fs::write(codex_home.join("auth.json"), "{}").expect("auth.json");
    let mut j = Journey::new("gpui_lead_clear", &sandbox);
    let repo = sandbox.fixture_repo("shop", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let (shop, orders) = io.handle().block_on(async {
        let shop = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        let orders = import(&mut j, &client, &sandbox, "orders").await;
        set_level(&mut j, &client, AgentControlLevel::Full).await;
        update_settings(&mut j, &client, |s| {
            let mut lead = s.agent_control.lead();
            lead.permission_mode = LeadPermissionMode(Some(PermissionMode::BypassPermissions));
            s.agent_control.lead = Some(lead);
        })
        .await;
        client
            .set_lead_harness(orders.clone(), Some(Harness::Codex))
            .await
            .expect("set_lead_harness");
        (shop, orders)
    });
    let mut shell = Shell::open(&io, &sandbox);

    j.step("the Lead has a running agent, a queue, a memory and a file in its scratch folder");
    let on_board = open_board(&mut shell, &shop);
    ask(&mut shell, "E2E_ONE");
    let first = next_lead(&mut shell, "");
    j.alias(&first, "$LEAD_ONE");
    let lead_ws = text(lead(&shell.dump()), "/workstream");
    j.alias(&lead_ws, "$LEAD_WS");
    let scratch = sandbox.app_data.join("lead-scratch").join(&first);
    std::fs::write(scratch.join("notes.txt"), "E2E_SCRATCH").expect("write to the scratch folder");
    let (child, child_ws) = io.handle().block_on(async {
        client
            .add_lead_queue_item(shop.clone(), "E2E_QUEUED".into(), "Next".into())
            .await
            .expect("add_lead_queue_item");
        let view = create_workstream(&mut j, &client, &shop, "Driven").await;
        let ws = text(&view, "/item/id");
        let mut mcp = lead_mcp(&mut j, &sandbox, &first, "$TOKEN_ONE", "").await;
        mcp.call(
            "lead_memory",
            json!({ "operation": "write", "name": "e2e.md", "content": MEMORY }),
        )
        .await;
        goal_stub::control(&sandbox, "hold", "");
        let spawned = mcp
            .call(
                "spawn_agent",
                json!({ "prompt": "E2E_CHILD", "title": "E2E child", "workstream_id": ws }),
            )
            .await;
        (text(&parsed(&spawned), "/sessionId"), ws)
    });
    j.alias(&child, "$CHILD");
    j.alias(&child_ws, "$CHILD_WS");
    let child_runs = !child.is_empty()
        && shell
            .wait(SETTLE, |d| lead(d)["running"] == json!([child_ws]))
            .0;
    goal_stub::clear(&sandbox, "hold");

    j.step("the chat is cleared in the dock, and its agent finishes before the next message");
    let mut other = Shell::open_as(&io, &sandbox, "w2", |c| c);
    let other_shows =
        open_board(&mut other, &shop) && open_lead_tab(&mut other, &shop, &lead_ws, &first);
    let confirmed = clear(&mut shell);
    let empty = cleared(&mut shell, &first) && shell.wait(SETTLE, |d| painted(d, "lead-dock")).0;
    let other_empty = cleared(&mut other, &first)
        && (other.wait(SETTLE, |d| {
            painted(d, "composer:mode") && !painted(d, "composer:clear")
        }))
        .0;
    let still_driven = lead(&shell.dump())["running"] == json!([child_ws]);
    goal_stub::control(&sandbox, "release", "");
    let ended = io.handle().block_on(async {
        let release = sandbox.root.join("goal-control").join("release");
        eventually(SETTLE, || !release.exists()).await;
        row(&client, &lead_ws, &first).await
    });
    j.guard(
        "both desktops drop the old chat, its agent keeps running, and the old conversation stays listed and stopped",
        on_board
            && child_runs
            && other_shows
            && confirmed
            && empty
            && other_empty
            && still_driven
            && ended.archived_at.is_none()
            && resumed(&sandbox, &first) == [false],
        json!({
            "childRuns": child_runs, "otherShowed": other_shows, "confirmed": confirmed,
            "empty": empty, "otherEmpty": other_empty, "stillDriven": still_driven,
            "listed": ended.archived_at.is_none(), "launches": resumed(&sandbox, &first),
        }),
    );

    j.step("the next message comes from the ask bar, which has the keyboard");
    shell.type_text("E2E_TWO");
    shell.key("enter");
    let second = next_lead(&mut shell, &first);
    j.alias(&second, "$LEAD_TWO");
    let carried = io.handle().block_on(async {
        let queue = client
            .list_lead_queue(shop.clone())
            .await
            .expect("list_lead_queue");
        let told = arrives(&client, &second, "E2E child", SETTLE).await;
        let parent = row(&client, &child_ws, &child).await.parent_session_id;
        let mut mcp = lead_mcp(&mut j, &sandbox, &second, "$TOKEN_TWO", "").await;
        let read = mcp.call(
            "lead_memory",
            json!({ "operation": "read", "name": "e2e.md" }),
        );
        json!({
            "ownsAgent": parent.as_ref() == Some(&second),
            "toldAgentFinished": told,
            "queue": queue.iter().map(|i| i.title.clone()).collect::<Vec<_>>(),
            "memory": read.await.to_string().contains("E2E_MEMORY"),
            "scratch": std::fs::read_to_string(scratch.join("notes.txt")).unwrap_or_default(),
        })
    });
    let heard = io.handle().block_on(async {
        json!({
            "old": hears(&client, &first, "E2E_TWO").await,
            "new": hears(&client, &second, "E2E_TWO").await,
            "newHasOldChat": hears(&client, &second, "E2E_ONE").await,
            "launches": resumed(&sandbox, &second),
        })
    });
    j.guard(
        "it starts a new conversation, which holds the agent, its report, the queue and the memory",
        !second.is_empty()
            && heard == json!({ "old": 0, "new": 1, "newHasOldChat": 0, "launches": [false] })
            && carried
                == json!({
                    "ownsAgent": true, "toldAgentFinished": true, "queue": ["E2E_QUEUED"],
                    "memory": true, "scratch": "E2E_SCRATCH",
                }),
        json!({ "heard": heard, "carried": carried }),
    );

    j.step("the Lead is only stopped, then messaged");
    let shown = open_lead_tab(&mut shell, &shop, &lead_ws, &second);
    let killed = io.handle().block_on(client.kill_session(second.clone()));
    let stopped = killed.is_ok() && shell.wait(SETTLE, |d| !live(d, &second)).0;
    let again = io.handle().block_on(async {
        let again = message_lead(&mut j, &client, &shop).await;
        eventually(SETTLE, || resumed(&sandbox, &second).len() == 2).await;
        again
    });
    let (back, _) = shell.wait(SETTLE, |d| live(d, &second));
    let same = again == second;
    let launches = resumed(&sandbox, &second);
    j.guard(
        "it resumes its conversation, in the tab that shows it",
        shown && stopped && back && same && launches == [false, true],
        json!({ "shown": shown, "stopped": stopped, "back": back, "same": same, "launches": launches }),
    );

    j.step("the chat is cleared in the Lead's own tab, and the next message is typed there");
    let confirmed = clear(&mut shell);
    let empty = cleared(&mut shell, &second);
    shell.type_text("E2E_THREE");
    shell.key("enter");
    let third = next_lead(&mut shell, &second);
    j.alias(&third, "$LEAD_THREE");
    let (bound, _) = shell.wait(SETTLE, |d| tab_keys(d).contains(&third));
    let one_tab = |d: &Value| tab_keys(d).iter().filter(|k| **k == third).count() == 1;
    let (one_tab, _) = shell.wait(SETTLE, one_tab);
    let heard = io.handle().block_on(async {
        json!({
            "old": hears(&client, &second, "E2E_THREE").await,
            "new": hears(&client, &third, "E2E_THREE").await,
            "launches": resumed(&sandbox, &third),
        })
    });
    j.guard(
        "the tab holds a new Lead, not a plain agent and not the old conversation",
        confirmed
            && empty
            && bound
            && one_tab
            && heard == json!({ "old": 0, "new": 1, "launches": [false] }),
        json!({ "confirmed": confirmed, "empty": empty, "bound": bound, "oneTab": one_tab, "heard": heard }),
    );

    j.step("the chat is cleared mid-turn, twice, with another project's message waiting in it");
    goal_stub::control_for(&sandbox, &third, "hold", "");
    let letter = io.handle().block_on(async {
        client
            .send_chat_message(third.clone(), "E2E_HELD".into(), vec![], None, None, None)
            .await
            .expect("send_chat_message");
        let peer = message_lead(&mut j, &client, &orders).await;
        j.alias(&peer, "$ORDERS_LEAD");
        let mut mcp = lead_mcp(&mut j, &sandbox, &peer, "$TOKEN_ORDERS", "").await;
        let sent = mcp.call(
            "message_lead",
            json!({ "project": "shop", "summary": "E2E_LETTER" }),
        );
        text(&parsed(&sent.await), "/id")
    });
    j.alias(&letter, "$LETTER");
    let confirmed = clear(&mut shell);
    io.handle()
        .block_on(client.clear_lead(third.clone()))
        .expect("clear_lead again");
    let fourth = next_lead_id(&io, &client, &shop, &third);
    j.alias(&fourth, "$LEAD_FOUR");
    let got = io.handle().block_on(async {
        arrives(&client, &fourth, &letter, START).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        json!({
            "letters": count(&client, &fourth, &letter).await,
            "heldMessage": hears(&client, &fourth, "E2E_HELD").await,
            "launches": resumed(&sandbox, &fourth),
            "oldLaunches": resumed(&sandbox, &third),
        })
    });
    j.guard(
        "the message starts a new Lead, which reads it once and nothing of the old chat",
        confirmed
            && got
                == json!({ "letters": 1, "heldMessage": 0, "launches": [false], "oldLaunches": [false] }),
        json!({ "confirmed": confirmed, "got": got }),
    );
    other.quit();

    j.step("a Codex Lead's chat is cleared and messaged from the ask bar");
    let peer = io.handle().block_on(message_lead(&mut j, &client, &orders));
    let on_board = open_board(&mut shell, &orders);
    let opened =
        shell.click("lead-dock-expand") && shell.wait(SETTLE, |d| painted(d, "composer:clear")).0;
    let confirmed = clear(&mut shell);
    let empty = cleared(&mut shell, &peer);
    ask(&mut shell, "E2E_CODEX");
    let next = next_lead(&mut shell, &peer);
    j.alias(&next, "$ORDERS_NEXT");
    let asked = |id: &str, method: &str| {
        lines(
            &sandbox
                .root
                .join("agent-control")
                .join(id)
                .join("requests.log"),
        )
        .iter()
        .filter(|l| l.contains(method))
        .count()
    };
    let heard = io.handle().block_on(async {
        json!({
            "old": hears(&client, &peer, "E2E_CODEX").await,
            "new": hears(&client, &next, "E2E_CODEX").await,
            "started": asked(&next, "thread/start"),
            "resumed": asked(&next, "thread/resume") + asked(&peer, "thread/resume"),
        })
    });
    j.guard(
        "a new thread starts, and the old one is not resumed",
        on_board
            && opened
            && confirmed
            && empty
            && heard == json!({ "old": 0, "new": 1, "started": 1, "resumed": 0 }),
        json!({ "opened": opened, "confirmed": confirmed, "empty": empty, "heard": heard }),
    );

    j.step("the new Codex Lead's chat is cleared, then its next Lead is archived");
    io.handle().block_on(async {
        client.clear_lead(next.clone()).await.expect("clear_lead");
        let mut mcp = lead_mcp(&mut j, &sandbox, &fourth, "$TOKEN_FOUR", "").await;
        let peers = parsed(&mcp.call("list_leads", json!({})).await);
        let cleared = peers.to_string().contains("orders");
        let last = message_lead(&mut j, &client, &orders).await;
        j.alias(&last, "$ORDERS_LAST");
        stop(&client, &last).await;
        client
            .set_session_archived(last.clone(), true)
            .await
            .expect("archive the Lead");
        let peers = parsed(&mcp.call("list_leads", json!({})).await);
        let archived = peers.to_string().contains("orders");
        j.guard(
            "other Leads can message the project after the clear, and not once its Lead is archived",
            last != next && cleared && !archived,
            json!({ "afterClear": cleared, "afterArchive": archived }),
        );
    });

    shell.quit();
    drop(server);
    j.finish();
}

fn next_lead_id(io: &Io, client: &RpcClient, project: &str, old: &str) -> String {
    io.handle().block_on(next_seated(client, project, old))
}

async fn next_seated(client: &RpcClient, project: &str, old: &str) -> String {
    let deadline = tokio::time::Instant::now() + START;
    loop {
        let sitting = (client.list_leads().await)
            .expect("list_leads")
            .into_iter()
            .find(|l| l.project_path == project)
            .and_then(|l| l.session_id)
            .filter(|id| id != old);
        match sitting {
            Some(id) => return id,
            None if tokio::time::Instant::now() > deadline => return String::new(),
            None => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

async fn stop(client: &RpcClient, session: &str) {
    (client.kill_session(session.to_string()).await).expect("stop the Lead");
    while (client.list_active_sessions().await)
        .expect("list_active_sessions")
        .iter()
        .any(|a| a.session.id == session)
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn tab_of(d: &Value, found: impl Fn(&Value) -> bool) -> Option<&Value> {
    tabs(d).find(|t| t["kind"] == "session" && found(t))
}

fn blank(d: &Value) -> Option<&Value> {
    tab_of(d, |t| t["key"].is_null() && t["view"]["unstarted"] == true)
}

fn blank_text(d: &Value) -> String {
    blank(d)
        .and_then(|t| t["view"]["composer"]["text"].as_str())
        .unwrap_or_default()
        .to_string()
}

fn blanked(shell: &mut Shell, old: &str) -> bool {
    shell
        .wait(SETTLE, |d| {
            !tab_keys(d).contains(&old.to_string())
                && blank(d).is_some()
                && painted(d, "composer:mode")
        })
        .0
}

fn focus_composer(shell: &mut Shell) {
    shell.nav(|n, window, cx| {
        let tab = n.active_view().and_then(|v| SessionTab::of(&v));
        if let Some(composer) = tab.and_then(|t| t.read(cx).composer(cx)) {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
    });
}

fn send_typed(shell: &mut Shell, text: &str) {
    focus_composer(shell);
    shell.type_text(text);
    shell.key("enter");
}

async fn heard_by(c: &RpcClient, workstream: &str, part: &str) -> Vec<(Session, usize)> {
    let rows = (c.list_sessions(workstream.to_string()).await).expect("list_sessions");
    let mut heard = Vec::new();
    for row in rows {
        let times = hears(c, &row.id, part).await;
        if times > 0 {
            heard.push((row, times));
        }
    }
    heard
}

// WHY: a send can take more than one step in the window, so the window that sends keeps running.
fn hearers(
    from: &mut Shell,
    io: &Io,
    client: &RpcClient,
    workstream: &str,
    part: &str,
) -> Vec<(Session, usize)> {
    let heard = || io.handle().block_on(heard_by(client, workstream, part));
    let deadline = Instant::now() + SETTLE;
    while heard().is_empty() && Instant::now() < deadline {
        from.wait(Duration::from_millis(100), |_| false);
    }
    pump(from, 1);
    heard()
}

fn only(heard: &[(Session, usize)], lead: bool) -> Option<&Session> {
    match heard {
        [(session, 1)] if session.lead == lead => Some(session),
        _ => None,
    }
}

fn brief(heard: &[(Session, usize)]) -> Value {
    (heard.iter())
        .map(|(s, times)| {
            json!({
                "id": s.id, "lead": s.lead, "times": times,
                "mode": s.requested_permission_mode, "effort": s.effort,
            })
        })
        .collect()
}

#[test]
fn gpui_lead_clear_sends() {
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_LEAD_POST_WAIT_MS", "500");
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_lead_clear_sends", &sandbox);
    let repo = sandbox.fixture_repo("shop", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let (shop, orders) = io.handle().block_on(async {
        let shop = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        let orders = import(&mut j, &client, &sandbox, "orders").await;
        set_level(&mut j, &client, AgentControlLevel::Full).await;
        update_settings(&mut j, &client, |s| {
            let mut lead = s.agent_control.lead();
            lead.permission_mode = LeadPermissionMode(Some(PermissionMode::BypassPermissions));
            s.agent_control.lead = Some(lead);
        })
        .await;
        (shop, orders)
    });
    let mut shell = Shell::open(&io, &sandbox);
    let on_board = open_board(&mut shell, &shop);
    let first = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&first, "$LEAD_ONE");
    let (listed, d) = shell.wait(START, |d| seated(d).as_deref() == Some(&first));
    let lead_ws = text(lead(&d), "/workstream");
    j.alias(&lead_ws, "$LEAD_WS");
    let mut other = Shell::open_as(&io, &sandbox, "w2", |c| c);
    let shown = on_board
        && listed
        && open_lead_tab(&mut shell, &shop, &lead_ws, &first)
        && open_board(&mut other, &shop)
        && open_lead_tab(&mut other, &shop, &lead_ws, &first);

    j.step("the chat is cleared while a second desktop has a message queued, a draft and a file in it, and an agent asks permission");
    let child = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &shop, "Driven").await;
        let ws = text(&view, "/item/id");
        j.alias(&ws, "$CHILD_WS");
        let mut mcp = lead_mcp(&mut j, &sandbox, &first, "$TOKEN_ONE", "").await;
        goal_stub::control(&sandbox, "ask", "");
        let spawned = mcp
            .call(
                "spawn_agent",
                json!({ "prompt": "E2E_CHILD", "title": "E2E child", "workstream_id": ws }),
            )
            .await;
        let child = text(&parsed(&spawned), "/sessionId");
        assert!(arrives(&client, &first, "asks permission", SETTLE).await);
        goal_stub::clear(&sandbox, "ask");
        child
    });
    j.alias(&child, "$CHILD");
    goal_stub::control_for(&sandbox, &first, "queue", "");
    send_typed(&mut other, "E2E_HOLD");
    io.handle()
        .block_on(arrives(&client, &first, "E2E_HOLD", SETTLE));
    send_typed(&mut other, "E2E_QUEUED");
    let queued = |d: &Value| {
        tabs(d).any(|t| {
            t["view"]["queued"]
                .as_array()
                .is_some_and(|q| !q.is_empty())
        })
    };
    let (chip, _) = other.wait(SETTLE, queued);
    let file = sandbox.root.join("notes.txt");
    std::fs::write(&file, "notes\n").expect("write the notes");
    let attached = other.click("composer:attach")
        && other
            .wait(SETTLE, |d| painted(d, "composer:attach:files"))
            .0
        && other.click("composer:attach:files");
    other.pick_paths(vec![file.clone()]);
    focus_composer(&mut other);
    other.type_text("E2E_DRAFT");
    let confirmed = clear(&mut shell);
    let empty = blanked(&mut shell, &first);
    let other_empty = blanked(&mut other, &first);
    let (kept, d) = other.wait(SETTLE, |d| {
        let text = blank_text(d);
        text.contains("E2E_QUEUED") && text.contains("E2E_DRAFT")
    });
    let files = blank(&d)
        .and_then(|t| {
            t["view"]["composer"]["attachments"]
                .as_array()
                .map(Vec::len)
        })
        .unwrap_or_default();
    let sent = io
        .handle()
        .block_on(heard_by(&client, &lead_ws, "E2E_QUEUED"));
    j.guard(
        "its unsent text, its queued message and its file stay in the emptied tab, sent to nobody",
        shown && chip && attached && confirmed && empty && other_empty && kept && files == 1
            && sent.is_empty(),
        json!({
            "shown": shown, "chip": chip, "attached": attached, "confirmed": confirmed, "empty": empty,
            "otherEmpty": other_empty, "text": blank_text(&d), "files": files, "sent": brief(&sent),
        }),
    );

    j.step("the desktop that cleared sends first, then the second one sends what it kept");
    send_typed(&mut shell, "E2E_FROM_A");
    let from_a = hearers(&mut shell, &io, &client, &lead_ws, "E2E_FROM_A");
    let second = only(&from_a, true)
        .map(|s| s.id.clone())
        .unwrap_or_default();
    j.alias(&second, "$LEAD_TWO");
    other.wait(SETTLE, |d| seated(d).as_deref() == Some(&second));
    focus_composer(&mut other);
    other.key("enter");
    let from_b = hearers(&mut other, &io, &client, &lead_ws, "E2E_QUEUED");
    let (one_tab, _) = other.wait(SETTLE, |d| {
        tab_keys(d).iter().filter(|k| **k == second).count() == 1 && blank_text(d).is_empty()
    });
    let told = io.handle().block_on(async {
        arrives(&client, &second, "asks permission", SETTLE).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        count(&client, &second, "asks permission").await
    });
    let reached = only(&from_b, true).is_some_and(|s| s.id == second);
    j.guard(
        "both messages reach the one new Lead, once each, and no plain agent starts",
        !second.is_empty() && second != first && reached && one_tab,
        json!({ "fromA": brief(&from_a), "fromB": brief(&from_b), "oneTab": one_tab }),
    );
    j.guard(
        "the new Lead is told once of the permission its agent still waits for",
        told == 1,
        json!({ "told": told }),
    );
    other.quit();
    io.handle().block_on(stop(&client, &child));

    j.step("a message is sent right after Clear, before the server's answer is back");
    let opened = open_lead_tab(&mut shell, &shop, &lead_ws, &second);
    focus_composer(&mut shell);
    shell.type_text("E2E_QUICK");
    let asked = shell.click("composer:clear") && shell.wait(SETTLE, |d| painted(d, CONFIRM)).0;
    shell.link().stalled.store(true, Relaxed);
    let confirmed = asked && shell.click(CONFIRM);
    let clicked = shell.click("composer:send");
    std::thread::sleep(Duration::from_millis(600));
    let held = shell.dump();
    let visible = tabs(&held).any(|t| {
        let composer = &t["view"]["composer"];
        composer["text"] == "E2E_QUICK" && composer["sendsAfterClear"] == true
    });
    shell.link().stalled.store(false, Relaxed);
    next_lead(&mut shell, &second);
    let quick = hearers(&mut shell, &io, &client, &lead_ws, "E2E_QUICK");
    let third = only(&quick, true).map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&third, "$LEAD_THREE");
    let (bound, _) = shell.wait(SETTLE, |d| live(d, &third));
    j.guard(
        "its text stays in view until the new Lead gets it, once",
        opened && confirmed && clicked && visible && bound && third != second,
        json!({
            "opened": opened, "confirmed": confirmed, "clicked": clicked, "visible": visible,
            "bound": bound, "heard": brief(&quick),
        }),
    );

    j.step("a message is sent right after Clear, and the server never answers");
    focus_composer(&mut shell);
    shell.type_text("E2E_UNANSWERED");
    let asked = shell.click("composer:clear") && shell.wait(SETTLE, |d| painted(d, CONFIRM)).0;
    shell.link().stalled.store(true, Relaxed);
    let confirmed = asked && shell.click(CONFIRM) && shell.click("composer:send");
    let shows = |t: &Value| {
        t["view"]["composer"]["text"] == "E2E_UNANSWERED"
            && t["view"]["composer"]["error"].is_string()
    };
    let (told, d) = shell.wait(SETTLE, |d| tabs(d).any(shows));
    let said = tab_of(&d, shows).map(|t| t["view"]["composer"]["error"].clone());
    shell.link().stalled.store(false, Relaxed);
    let empty = blanked(&mut shell, &third);
    let (kept, _) = shell.wait(SETTLE, |d| blank_text(d) == "E2E_UNANSWERED");
    let unsent = io
        .handle()
        .block_on(heard_by(&client, &lead_ws, "E2E_UNANSWERED"));
    j.guard(
        "the composer says so and keeps the text, also once the clear turns out to have worked",
        confirmed && told && empty && kept && unsent.is_empty(),
        json!({ "confirmed": confirmed, "said": said, "empty": empty, "kept": kept, "heard": brief(&unsent) }),
    );

    j.step(
        "the bar's permission and effort are lowered before the message that starts the next Lead",
    );
    let pick = |shell: &mut Shell, menu: &str, item: &str| {
        let row = format!("{menu}:{item}");
        shell.click(menu) && shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
    };
    let before = shell.dump()["shell"]["controls"]["permission"]["mode"].clone();
    let picked = pick(&mut shell, "status:permission", "default")
        && pick(&mut shell, "status:effort", "low");
    let (shown, _) = shell.wait(SETTLE, |d| {
        let bar = &d["shell"]["controls"];
        bar["permission"]["mode"] == "default" && bar["effort"]["active"] == "low"
    });
    focus_composer(&mut shell);
    shell.key("enter");
    let started = hearers(&mut shell, &io, &client, &lead_ws, "E2E_UNANSWERED");
    let fourth = only(&started, true).cloned();
    let fourth_id = fourth.as_ref().map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&fourth_id, "$LEAD_FOUR");
    let modes: Vec<bool> = goal_stub::launches(&sandbox, &fourth_id)
        .iter()
        .map(|argv| argv.contains("--permission-mode default") && argv.contains("--effort low"))
        .collect();
    let (bar, d) = shell.wait(SETTLE, |d| {
        live(d, &fourth_id) && d["shell"]["controls"]["permission"]["mode"] == "default"
    });
    j.guard(
        "the bar showed the old Lead's bypass, and the new Lead runs with what was picked",
        before == "bypassPermissions" && picked && shown && modes == [true] && bar,
        json!({
            "before": before, "picked": picked, "shown": shown, "asPicked": modes,
            "after": d["shell"]["controls"]["permission"]["mode"], "heard": brief(&started),
        }),
    );

    j.step("the chat is cleared, the Lead is turned off, and a message is typed in that tab");
    let confirmed = clear(&mut shell);
    let empty = blanked(&mut shell, &fourth_id);
    let lead_on = async |j: &mut Journey, on: bool| {
        update_settings(j, &client, |s| {
            let mut lead = s.agent_control.lead();
            lead.enabled = on;
            s.agent_control.lead = Some(lead);
        })
        .await
    };
    io.handle().block_on(lead_on(&mut j, false));
    send_typed(&mut shell, "E2E_OFF");
    let off = hearers(&mut shell, &io, &client, &lead_ws, "E2E_OFF");
    if let Some(chat) = only(&off, false) {
        j.alias(&chat.id, "$NORMAL_CHAT");
    }
    j.guard(
        "it starts a normal chat",
        confirmed && empty && only(&off, false).is_some(),
        json!({ "confirmed": confirmed, "empty": empty, "heard": brief(&off) }),
    );
    io.handle().block_on(lead_on(&mut j, true));

    j.step("an old Lead's chat is opened to read while no Lead sits, and the app restarts");
    shell.nav(|n, _, cx| n.select_agent_tab(&lead_ws, &third, "Lead Engineer", cx));
    let reads = |d: &Value| {
        tab_of(d, |t| {
            t["key"] == third.as_str() && t["view"]["live"] == false
        })
        .is_some()
    };
    let (read, _) = shell.wait(SETTLE, reads);
    let mut shell = shell.reopen(&io, &sandbox);
    shell.nav(|n, _, cx| {
        n.go(Route::workstream(&shop, &lead_ws), cx);
        n.select_agent_tab(&lead_ws, &third, "Lead Engineer", cx);
    });
    shell.wait(Duration::from_secs(5), |_| false);
    let (still, _) = shell.wait(SETTLE, reads);
    j.guard(
        "the tab still shows that chat",
        read && still,
        json!({ "read": read, "still": still }),
    );

    let mut sitting = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&sitting, "$LEAD_FIVE");
    shell.nav(|n, _, cx| n.go(Route::project(&shop), cx));
    let opened = shell.wait(SETTLE, |d| painted(d, "lead-dock")).0
        && shell
            .wait(START, |d| seated(d).as_deref() == Some(&sitting))
            .0
        && shell.click("lead-dock-expand");
    for (step, elsewhere, held, typed, alias) in [
        (
            "a draft with a list is left in the board's dock, and the chat is cleared there",
            false,
            None,
            Some("E2E_DOCKED one\ntwo\n- three"),
            "$LEAD_DOCKED",
        ),
        (
            "a message with line breaks waits in the board's dock, and the chat is cleared there",
            false,
            Some("E2E_WAITED one\n\n- two\n- three"),
            None,
            "$LEAD_WAITED",
        ),
        (
            "the same with a draft too, and the chat is cleared from another client",
            true,
            Some("E2E_BOTH one\n- two"),
            Some("E2E_DRAFT three\nfour"),
            "$LEAD_BOTH",
        ),
    ] {
        j.step(step);
        let ready = shell
            .wait(START, |d| {
                painted(d, "composer:clear") && lead(d)["dock"] == "open"
            })
            .0;
        pump(&mut shell, 2);
        shell.click("composer:input");
        let waits = held.is_none_or(|held| {
            goal_stub::control_for(&sandbox, &sitting, "queue", "");
            type_lines(&mut shell, "E2E_BUSY");
            shell.key("enter");
            io.handle()
                .block_on(arrives(&client, &sitting, "E2E_BUSY", SETTLE));
            type_lines(&mut shell, held);
            shell.key("enter");
            shell.wait(SETTLE, |d| painted_as(d, "queued:").is_some()).0
        });
        type_lines(&mut shell, typed.unwrap_or_default());
        let confirmed = match elsewhere {
            true => (io.handle().block_on(client.clear_lead(sitting.clone()))).is_ok(),
            false => clear(&mut shell),
        };
        let kept = [held, typed].into_iter().flatten().collect::<Vec<_>>();
        let kept = kept.join("\n\n");
        let (stays, shown) = kept_in_dock(&mut shell, &kept);
        shell.type_text(" E2E_MORE");
        shell.key("enter");
        let next = next_lead(&mut shell, &sitting);
        j.alias(&next, alias);
        hearers(&mut shell, &io, &client, &lead_ws, "E2E_MORE");
        let got = said_to(&sandbox, &next);
        let (bound, _) = shell.wait(SETTLE, |d| {
            lead(d)["dock"] == "open"
                && seated(d).as_deref() == Some(&next)
                && painted(d, "composer:clear")
        });
        j.guard(
            "the dock stays open on it as typed, takes more, and the next Lead gets exactly that",
            opened
                && ready
                && waits
                && confirmed
                && stays
                && shown == kept
                && got == [format!("{kept} E2E_MORE")]
                && bound,
            json!({
                "opened": opened, "ready": ready, "waits": waits, "confirmed": confirmed,
                "staysOpen": stays, "shown": shown, "got": got, "bound": bound,
            }),
        );
        sitting = next;
    }

    j.step("a kept draft's dock is minimized, the board is left and shown again, and the dock is opened");
    let draft = "E2E_BACK one\n- two";
    let kept = keep_draft(&mut shell, draft);
    shell.nav(|n, _, cx| n.go(Route::project(&orders), cx));
    shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    shell.nav(|n, _, cx| n.go(Route::project(&shop), cx));
    let (back, _) = shell.wait(SETTLE, |d| {
        lead(d)["dock"] == "open" && lead(d)["composer"] == draft
    });
    let docked = shell.click("lead-dock-minimize")
        && (shell.wait(SETTLE, |d| {
            lead(d)["dock"] == "closed" && lead(d)["ask"] == ""
        }))
        .0;
    let again = shell.click("lead-dock-expand")
        && (shell.wait(SETTLE, |d| {
            lead(d)["dock"] == "open" && lead(d)["composer"] == draft
        }))
        .0;
    pump(&mut shell, 1);
    shell.key("enter");
    let next = next_lead(&mut shell, &sitting);
    j.alias(&next, "$LEAD_BACK");
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_BACK");
    let got = said_to(&sandbox, &next);
    j.guard(
        "the draft is there each time, and the next Lead gets it as typed",
        kept && back && docked && again && got == [draft],
        json!({
            "kept": kept, "back": back, "docked": docked,
            "again": again, "got": got,
        }),
    );

    j.step("a kept draft outlives the app, and a new Lead is asked from the ask bar");
    let draft = "E2E_KEPT one\n- two";
    let sitting = next;
    let confirmed = keep_draft(&mut shell, draft);
    let mut shell = shell.reopen(&io, &sandbox);
    let closed = open_board(&mut shell, &shop) && lead(&shell.dump())["dock"] == "closed";
    let holds = |d: &Value| lead(d)["dock"] == "open" && lead(d)["composer"] == draft;
    let ways = ["chevron", "row", "shortcut"].map(|way| {
        let went = match way {
            "chevron" => {
                shell.wait(SETTLE, |d| painted(d, "lead-dock-expand")).0
                    && shell.click("lead-dock-expand")
            }
            "row" => shell.click(&format!("projects-lead:{shop}")),
            _ => shell.chord("lead.open").1,
        };
        let up = shell.wait(SETTLE, holds).0;
        pump(&mut shell, 1);
        shell.click("lead-dock-minimize");
        let down = shell.wait(SETTLE, |d| lead(d)["dock"] == "closed").0;
        went && up && down
    });
    ask(&mut shell, "E2E_BAR");
    let next = next_lead(&mut shell, &sitting);
    j.alias(&next, "$LEAD_KEPT");
    let (beside, _) = shell.wait(SETTLE, holds);
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_BAR");
    pump(&mut shell, 1);
    shell.key("enter");
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_KEPT");
    let got = said_to(&sandbox, &next);
    j.guard(
        "the dock starts closed, every way in shows the draft, and the new Lead's chat holds it",
        confirmed && closed && ways == [true; 3] && beside && got == ["E2E_BAR", draft],
        json!({
            "confirmed": confirmed, "closed": closed, "ways": ways, "beside": beside, "got": got,
        }),
    );

    j.step("a kept draft is sent in Plan mode from the dock");
    let sitting = next;
    let confirmed = keep_draft(&mut shell, "E2E_PLAN");
    let for_lead = lead(&shell.dump())["hint"] == LEAD_HINT;
    let planned = composer_mode(&mut shell, "plan");
    let (unhinted, _) = shell.wait(SETTLE, |d| lead(d)["hint"].is_null());
    shell.click("composer:input");
    shell.key("enter");
    let (moved, d) = shell.wait(START, |d| {
        d["shell"]["route"].to_string().contains(&lead_ws)
            && tabs(d).any(|t| t["view"]["live"] == true)
    });
    let agent = (tabs(&d).find(|t| t["view"]["live"] == true))
        .and_then(|t| t["key"].as_str())
        .unwrap_or_default()
        .to_string();
    j.alias(&agent, "$PLANNER");
    let ordinary = only(
        &hearers(&mut shell, &io, &client, &lead_ws, "E2E_PLAN"),
        false,
    )
    .is_some_and(|s| s.id == agent);
    shell.nav(|n, _, cx| n.go(Route::project(&shop), cx));
    let (asks, d) = shell.wait(SETTLE, |d| {
        lead(d)["dock"] == "closed" && painted(d, "lead-dock-input")
    });
    let hidden = lead(&d)["composer"].is_null() && !painted(&d, "lead-dock-expand");
    j.guard(
        "it starts an agent in its own tab, and the dock goes back to the ask bar",
        confirmed
            && for_lead
            && planned
            && unhinted
            && moved
            && ordinary
            && agent != sitting
            && asks
            && hidden,
        json!({
            "confirmed": confirmed, "hintInGeneral": for_lead, "planned": planned,
            "noHintInPlan": unhinted, "moved": moved, "ordinary": ordinary, "asks": asks,
            "hidden": hidden,
        }),
    );

    j.step("the Lead is asked from the ask bar, cleared with nothing typed, and asked again");
    ask(&mut shell, "E2E_FIRST");
    let first_again = next_lead(&mut shell, &sitting);
    j.alias(&first_again, "$LEAD_FIRST");
    pump(&mut shell, 2);
    let confirmed = clear(&mut shell);
    let (bar, _) = shell.wait(SETTLE, |d| {
        seated(d).is_none() && lead(d)["dock"] == "closed"
    });
    pump(&mut shell, 1);
    shell.type_text("E2E_SECOND");
    shell.key("enter");
    let last = next_lead(&mut shell, &first_again);
    j.alias(&last, "$LEAD_SECOND");
    shell.wait(SETTLE, |d| lead(d)["dock"] == "open");
    pump(&mut shell, 1);
    shell.type_text("E2E_ON");
    let (typed, d) = shell.wait(SETTLE, |d| lead(d)["composer"] == "E2E_ON");
    j.guard(
        "the keyboard goes to the ask bar and then to the new chat",
        confirmed && bar && typed && lead(&d)["ask"] == "",
        json!({
            "confirmed": confirmed, "askBar": bar, "composer": lead(&d)["composer"],
            "ask": lead(&d)["ask"],
        }),
    );
    shell.quit();

    io.handle().block_on(async {
        j.step("a second desktop sends into a Lead that was cleared and is still exiting");
        let peer = message_lead(&mut j, &client, &shop).await;
        j.alias(&peer, "$LEAD_SIX");
        let mut mcp = lead_mcp(&mut j, &sandbox, &peer, "$TOKEN_SIX", "").await;
        goal_stub::control(&sandbox, "slow-exit", "");
        let one = message_lead(&mut j, &client, &orders).await;
        j.alias(&one, "$ORDERS_ONE");
        goal_stub::clear(&sandbox, "slow-exit");
        let ws = (client.list_leads().await.expect("list_leads").into_iter())
            .find(|l| l.project_path == orders)
            .and_then(|l| l.workstream_id)
            .expect("the Lead's workstream");
        j.alias(&ws, "$ORDERS_WS");
        client.clear_lead(one.clone()).await.expect("clear_lead");
        let into = client
            .send_chat_message(one.clone(), "E2E_LATE".into(), vec![], None, None, None)
            .await;
        let two = message_lead(&mut j, &client, &orders).await;
        j.alias(&two, "$ORDERS_TWO");
        j.guard(
            "it is refused, and the next message still starts a new conversation",
            into.as_ref().is_err_and(|e| e.code == "session_not_found") && two != one,
            json!({ "refused": into.map_err(|e| e.code), "newLead": two != one }),
        );

        j.step("the second chat is cleared too, then the first one is archived");
        client.clear_lead(two.clone()).await.expect("clear_lead");
        client
            .set_session_archived(one.clone(), true)
            .await
            .expect("archive the first chat");
        let sent = parsed(
            &mcp.call(
                "message_lead",
                json!({ "project": "orders", "summary": "E2E_LETTER" }),
            )
            .await,
        );
        let letter = text(&sent, "/id");
        j.alias(&letter, "$LETTER");
        j.guard(
            "another project's Lead can still message it",
            !letter.is_empty(),
            json!({ "error": sent["error"] }),
        );
        let three = next_seated(&client, &orders, &two).await;
        j.alias(&three, "$ORDERS_THREE");
        let got = arrives(&client, &three, &letter, START).await;
        j.guard("a new Lead gets that message", got, json!({ "got": got }));
    });
    drop(server);
    j.finish();
}

fn mode(d: &Value) -> Value {
    d["shell"]["controls"]["permission"]["mode"].clone()
}

fn pick_mode(shell: &mut Shell, to: &str) -> bool {
    let row = format!("status:permission:{to}");
    shell.click("status:permission")
        && shell.wait(SETTLE, |d| painted(d, &row)).0
        && shell.click(&row)
        && shell.wait(SETTLE, |d| mode(d) == to).0
}

fn new_agent_tab(shell: &mut Shell) -> bool {
    let count = tabs(&shell.dump()).count();
    shell.chord("tab.new").1
        && shell
            .wait(SETTLE, |d| {
                tabs(d).count() == count + 1 && blank(d).is_some() && painted(d, "composer:mode")
            })
            .0
}

fn pump(shell: &mut Shell, secs: u64) -> Value {
    shell.wait(Duration::from_secs(secs), |_| false).1
}

fn modes_run(sandbox: &Sandbox, session: &str) -> Vec<String> {
    goal_stub::launches(sandbox, session)
        .iter()
        .filter_map(|argv| argv.split("--permission-mode ").nth(1))
        .filter_map(|rest| rest.split_whitespace().next().map(str::to_string))
        .collect()
}

const LEAD_HINT: &str = "Ask the Lead to start, check or land work…";

fn handoff_path(name: &str) -> String {
    format!("/thoughts/shared/handoffs/{name}.md")
}

fn write_handoff(io: &Io, j: &mut Journey, at: (&Sandbox, &RpcClient, &str), lead: &str) -> bool {
    let (sandbox, client, project) = at;
    let path = format!("{{cwd}}{}", handoff_path(lead));
    let wrote = json!({
        "type": "assistant", "parent_tool_use_id": null, "session_id": "{sid}",
        "message": { "role": "assistant", "content": [{
            "type": "tool_use", "id": "toolu-handoff", "name": "Write",
            "input": { "file_path": path, "content": "# Handoff\n" },
        }] },
    });
    let done = json!({
        "type": "user", "parent_tool_use_id": null, "session_id": "{sid}",
        "message": { "role": "user", "content": [{
            "type": "tool_result", "tool_use_id": "toolu-handoff", "content": "File created",
        }] },
    });
    goal_stub::control_for(sandbox, lead, "script", &format!("{wrote}\n{done}"));
    io.handle().block_on(message_lead(j, client, project)) == lead
}

fn clear_with_handoff(shell: &mut Shell) -> bool {
    pump(shell, 3);
    shell.click("composer:clear")
        && shell
            .wait(SETTLE, |d| {
                painted(d, CONFIRM) && painted(d, "clear-context:handoff")
            })
            .0
        && shell.click(CONFIRM)
}

fn staged(t: &Value, list: &str, lead: &str) -> bool {
    (t["view"]["composer"][list].as_array().into_iter().flatten()).any(|doc| {
        doc["path"]
            .as_str()
            .is_some_and(|p| p.ends_with(&handoff_path(lead)))
    })
}

fn received(sandbox: &Sandbox, session: &str, said: &str, lead: &str) -> Value {
    let reads: Vec<bool> = goal_stub::stdin(sandbox, session)
        .iter()
        .filter(|line| line["type"] == "user")
        .map(Value::to_string)
        .filter(|line| line.contains(said))
        .map(|line| line.contains(&handoff_path(lead)))
        .collect();
    json!(reads)
}

fn said_to(sandbox: &Sandbox, session: &str) -> Vec<String> {
    goal_stub::stdin(sandbox, session)
        .iter()
        .filter(|line| line["type"] == "user")
        .map(|line| text(line, "/message/content"))
        .collect()
}

fn type_lines(shell: &mut Shell, typed: &str) {
    for (i, line) in typed.split('\n').enumerate() {
        if i > 0 {
            shell.key("shift-enter");
        }
        shell.type_text(line);
    }
}

fn painted_as<'a>(d: &'a Value, prefix: &str) -> Option<&'a str> {
    (d["painted"].as_array().into_iter().flatten()).find_map(|id| id.as_str()?.strip_prefix(prefix))
}

fn keep_draft(shell: &mut Shell, draft: &str) -> bool {
    pump(shell, 2);
    shell.click("composer:input");
    type_lines(shell, draft);
    clear(shell) && kept_in_dock(shell, draft).0
}

fn kept_in_dock(shell: &mut Shell, draft: &str) -> (bool, String) {
    let closed = Cell::new(false);
    let watch = |d: &Value| closed.set(closed.get() || lead(d)["dock"] != "open");
    let (emptied, _) = shell.wait(SETTLE, |d| {
        watch(d);
        seated(d).is_none() && !painted(d, "composer:clear") && lead(d)["composer"] == draft
    });
    let (_, d) = shell.wait(Duration::from_secs(2), |d| {
        watch(d);
        false
    });
    let seen = emptied && painted(&d, "composer:input") && !painted(&d, "composer:clear");
    (seen && !closed.get(), text(lead(&d), "/composer"))
}

fn composer_mode(shell: &mut Shell, to: &str) -> bool {
    let row = format!("composer:mode:{to}");
    shell.click("composer:mode") && shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

fn hint(t: Option<&Value>) -> Value {
    t.map(|t| t["view"]["composer"]["hint"].clone())
        .unwrap_or_default()
}

#[test]
fn gpui_lead_clear_tabs() {
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_LEAD_POST_WAIT_MS", "500");
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(&codex_home).expect("the user's codex home");
    std::fs::write(codex_home.join("auth.json"), "{}").expect("auth.json");
    let mut j = Journey::new("gpui_lead_clear_tabs", &sandbox);
    let repo = sandbox.fixture_repo("shop", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let shop = io.handle().block_on(async {
        let shop = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        set_level(&mut j, &client, AgentControlLevel::Full).await;
        update_settings(&mut j, &client, |s| {
            s.providers.codex.selected_models = vec!["gpt-5.6-sol".into()];
        })
        .await;
        shop
    });
    let setting = |j: &mut Journey, to: PermissionMode| {
        io.handle().block_on(update_settings(j, &client, |s| {
            let mut lead = s.agent_control.lead();
            lead.permission_mode = LeadPermissionMode(Some(to));
            s.agent_control.lead = Some(lead);
        }));
    };
    let mut shell = Shell::open(&io, &sandbox);
    setting(&mut j, PermissionMode::Default);
    let on_board = open_board(&mut shell, &shop);
    let first = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&first, "$LEAD_ONE");
    let (listed, d) = shell.wait(START, |d| seated(d).as_deref() == Some(&first));
    let lead_ws = text(lead(&d), "/workstream");
    j.alias(&lead_ws, "$LEAD_WS");

    for (case, set, runs, stopped) in [
        (
            "the Lead was raised to bypass",
            PermissionMode::Default,
            "bypassPermissions",
            false,
        ),
        (
            "the Lead was lowered to default, under a bypass setting",
            PermissionMode::BypassPermissions,
            "default",
            false,
        ),
        (
            "the Lead is stopped",
            PermissionMode::BypassPermissions,
            "default",
            true,
        ),
    ] {
        j.step(&format!("a new agent tab beside the Lead: {case}"));
        setting(&mut j, set);
        let opened = open_lead_tab(&mut shell, &shop, &lead_ws, &first);
        let picked = pick_mode(&mut shell, runs);
        if stopped {
            io.handle().block_on(stop(&client, &first));
            shell.wait(SETTLE, |d| !live(d, &first));
        }
        let added = new_agent_tab(&mut shell);
        let d = pump(&mut shell, 2);
        let shown = mode(&d);
        let hints = json!([
            hint(tab_of(&d, |t| t["key"] == first.as_str())),
            hint(blank(&d))
        ]);
        let said = format!("E2E_TAB_{}_{stopped}", runs.to_uppercase());
        send_typed(&mut shell, &said);
        let heard = hearers(&mut shell, &io, &client, &lead_ws, &said);
        let agent = only(&heard, false).cloned();
        let id = agent.as_ref().map(|s| s.id.clone()).unwrap_or_default();
        j.alias(&id, format!("$AGENT_{}_{stopped}", runs.to_uppercase()));
        let (both, d) = shell.wait(SETTLE, |d| {
            let keys = tab_keys(d);
            keys.contains(&first) && keys.contains(&id) && live(d, &id)
        });
        let ran = modes_run(&sandbox, &id);
        j.guard(
            "it starts its own agent in the mode its bar showed, and the Lead hears nothing",
            on_board
                && listed
                && opened
                && picked
                && added
                && both
                && ran.len() == 1
                && json!(ran[0]) == shown
                && mode(&d) == shown,
            json!({
                "opened": opened, "picked": picked, "added": added, "both": both,
                "shown": shown, "ran": ran, "after": mode(&d), "heard": brief(&heard),
            }),
        );
        j.guard(
            "only the Lead's own tab says to ask the Lead",
            hints == json!([LEAD_HINT, null]),
            json!({ "leadAndNewTab": hints }),
        );
    }

    j.step("another engine is picked in a new agent tab");
    let added = new_agent_tab(&mut shell);
    let codex = "status:model:codex:gpt-5.6-sol";
    let menu = shell.click("status:model") && shell.wait(SETTLE, |d| painted(d, codex)).0;
    let picked = shell.click(codex)
        && shell
            .wait(SETTLE, |d| d["shell"]["controls"]["harness"] == "codex")
            .0;
    send_typed(&mut shell, "E2E_CODEX_TAB");
    let heard = hearers(&mut shell, &io, &client, &lead_ws, "E2E_CODEX_TAB");
    let agent = only(&heard, false).cloned();
    let id = agent.as_ref().map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&id, "$AGENT_CODEX");
    let (both, _) = shell.wait(SETTLE, |d| {
        let keys = tab_keys(d);
        keys.contains(&first) && keys.contains(&id)
    });
    j.guard(
        "that engine runs the agent",
        added && menu && picked && both && agent.is_some_and(|s| s.harness == Harness::Codex),
        json!({ "added": added, "menu": menu, "picked": picked, "both": both, "heard": brief(&heard) }),
    );

    j.step("the chat is cleared, and nobody messages the Lead");
    setting(&mut j, PermissionMode::Default);
    io.handle().block_on(message_lead(&mut j, &client, &shop));
    let mut other = Shell::open_as(&io, &sandbox, "w2", |c| c);
    let opened = open_lead_tab(&mut shell, &shop, &lead_ws, &first)
        && open_board(&mut other, &shop)
        && open_lead_tab(&mut other, &shop, &lead_ws, &first);
    let confirmed = clear(&mut shell);
    let empty = blanked(&mut shell, &first) && blanked(&mut other, &first);
    pump(&mut shell, 3);
    let still = blank(&shell.dump()).is_some() && blank(&pump(&mut other, 1)).is_some();
    j.guard(
        "both emptied tabs stay empty",
        opened && confirmed && empty && still,
        json!({ "opened": opened, "confirmed": confirmed, "empty": empty, "still": still }),
    );

    j.step("one desktop starts the next Lead and raises its mode, while the other's link is slow");
    focus_composer(&mut other);
    other.type_text("E2E_RACE");
    let before = mode(&other.dump());
    other.link().stalled.store(true, Relaxed);
    send_typed(&mut shell, "E2E_NEXT");
    let next = hearers(&mut shell, &io, &client, &lead_ws, "E2E_NEXT");
    let second = only(&next, true).map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&second, "$LEAD_TWO");
    let shown = shell.wait(START, |d| live(d, &second)).0;
    let raised = pick_mode(&mut shell, "bypassPermissions");
    io.handle().block_on(async {
        let asked = || {
            (goal_stub::stdin(&sandbox, &second).iter())
                .any(|l| l["request"]["mode"] == "bypassPermissions")
        };
        eventually(SETTLE, asked).await;
    });
    let stale = mode(&other.dump());
    other.key("enter");
    std::thread::sleep(Duration::from_secs(2));
    other.link().stalled.store(false, Relaxed);
    let keeps = |d: &Value| {
        tab_of(d, |t| {
            t["view"]["composer"]["text"] == "E2E_RACE"
                && t["view"]["composer"]["error"].is_string()
        })
        .map(|t| t["view"]["composer"]["error"].clone())
    };
    let (_, d) = other.wait(SETTLE, |d| keeps(d).is_some());
    let refused = keeps(&d).is_some_and(|e| e.to_string().contains("permission mode"));
    let raced = io
        .handle()
        .block_on(heard_by(&client, &lead_ws, "E2E_RACE"));
    j.guard(
        "a message sent under the lower mode is not run in the higher one, and its text stays",
        shown && raised && before == "default" && stale == "default" && refused && raced.is_empty(),
        json!({
            "shown": shown, "raised": raised, "before": before, "stale": stale,
            "said": keeps(&d), "heard": brief(&raced),
        }),
    );

    j.step("the other desktop's emptied tab catches up");
    let (follows, d) = other.wait(SETTLE, |d| {
        live(d, &second) && mode(d) == "bypassPermissions" && blank(d).is_none()
    });
    let kept = keeps(&d).is_some();
    let lowered = pick_mode(&mut other, "default");
    let (agrees, _) = shell.wait(SETTLE, |d| mode(d) == "default");
    focus_composer(&mut other);
    other.key("enter");
    let sent = hearers(&mut other, &io, &client, &lead_ws, "E2E_RACE");
    j.guard(
        "it shows the Lead's own chat and mode, a pick there changes that Lead, and the message goes to it",
        follows
            && kept
            && lowered
            && agrees
            && only(&sent, true).is_some_and(|s| s.id == second),
        json!({
            "follows": follows, "kept": kept, "lowered": lowered, "agrees": agrees,
            "heard": brief(&sent),
        }),
    );

    j.step(
        "the chat is cleared again, one desktop closes, and the next Lead runs in bypass and stops",
    );
    setting(&mut j, PermissionMode::BypassPermissions);
    let confirmed = clear(&mut shell);
    let empty = blanked(&mut shell, &second) && blanked(&mut other, &second);
    let third = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&third, "$LEAD_THREE");
    let (moved, _) = shell.wait(START, |d| live(d, &third));
    io.handle().block_on(stop(&client, &third));
    let moved = moved && shell.wait(SETTLE, |d| !live(d, &third)).0;
    let mut other = other.reopen_as(&io, &sandbox, "w2", |c| c);
    other.nav(|n, _, cx| n.go(Route::workstream(&shop, &lead_ws), cx));
    let (follows, d) = other.wait(SETTLE, |d| {
        tab_keys(d).contains(&third) && blank(d).is_none() && mode(d) == "bypassPermissions"
    });
    send_typed(&mut other, "E2E_STOPPED");
    let heard = hearers(&mut other, &io, &client, &lead_ws, "E2E_STOPPED");
    let ran = modes_run(&sandbox, &third);
    j.guard(
        "the emptied tab opens the stopped Lead's chat after a restart, and that Lead runs again as shown",
        confirmed
            && empty
            && moved
            && follows
            && only(&heard, true).is_some_and(|s| s.id == third)
            && ran == ["bypassPermissions", "bypassPermissions"],
        json!({
            "confirmed": confirmed, "empty": empty, "moved": moved, "follows": follows,
            "mode": mode(&d), "ran": ran, "heard": brief(&heard),
        }),
    );

    j.step("a message starts the next Lead, and the answer never comes back");
    let shown = open_lead_tab(&mut shell, &shop, &lead_ws, &third);
    let confirmed = shown && clear(&mut shell);
    let empty = blanked(&mut shell, &third) && blanked(&mut other, &third);
    focus_composer(&mut shell);
    shell.type_text("E2E_DROPPED");
    shell.link().stalled.store(true, Relaxed);
    shell.key("enter");
    let got = hearers(&mut shell, &io, &client, &lead_ws, "E2E_DROPPED");
    let fourth = only(&got, true).map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&fourth, "$LEAD_FOUR");
    shell.link().cut(true);
    shell.link().stalled.store(false, Relaxed);
    let typed = |d: &Value| tab_of(d, |t| t["view"]["composer"]["text"] == "E2E_DROPPED").is_some();
    let (failed, _) = shell.wait(SETTLE, |d| {
        typed(d) && tabs(d).any(|t| t["view"]["composer"]["error"].is_string())
    });
    shell.link().cut(false);
    let (follows, d) = shell.wait(SETTLE, |d| live(d, &fourth));
    let kept = typed(&d);
    pump(&mut shell, 2);
    focus_composer(&mut shell);
    shell.key("enter");
    let (taken, _) = shell.wait(SETTLE, |d| !typed(d));
    pump(&mut shell, 2);
    let retried = hearers(&mut shell, &io, &client, &lead_ws, "E2E_DROPPED");
    j.guard(
        "sending it again leaves it in that Lead's chat once",
        confirmed
            && empty
            && failed
            && follows
            && kept
            && taken
            && only(&retried, true).is_some_and(|s| s.id == fourth),
        json!({
            "confirmed": confirmed, "empty": empty, "failed": failed, "follows": follows,
            "kept": kept, "taken": taken, "heard": brief(&retried),
        }),
    );

    j.step("an emptied tab with a draft goes back to the Lead while another tab shows its chat");
    let confirmed = clear(&mut shell);
    let empty = blanked(&mut shell, &fourth);
    let planning = composer_mode(&mut shell, "plan");
    let fifth = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&fifth, "$LEAD_FIVE");
    let blank_id = blank(&shell.dump()).map(|t| t["id"].clone());
    let opened = open_lead_tab(&mut shell, &shop, &lead_ws, &fifth);
    focus_composer(&mut shell);
    shell.type_text("E2E_THERE");
    let blank_tab = blank_id.unwrap_or_default();
    let back = shell.click(&format!("tab:1:{blank_tab}"))
        && shell.wait(SETTLE, |d| painted(d, "composer:mode")).0;
    focus_composer(&mut shell);
    shell.type_text("E2E_HERE");
    let general = composer_mode(&mut shell, "general");
    let (joined, d) = shell.wait(SETTLE, |d| {
        painted(d, "composer:clear")
            && blank(d).is_none()
            && tab_of(d, |t| t["key"] == fifth.as_str())
                .is_some_and(|t| t["view"]["composer"]["text"] == "E2E_HERE\n\nE2E_THERE")
    });
    let one = tab_keys(&d).iter().filter(|k| **k == fifth).count();
    j.guard(
        "the open chat stays and takes the draft ahead of its own",
        confirmed && empty && planning && opened && back && general && joined && one == 1,
        json!({
            "confirmed": confirmed, "empty": empty, "planning": planning, "opened": opened,
            "back": back, "general": general, "joined": joined, "tabs": one,
        }),
    );
    other.quit();

    let at = (&sandbox, &*client, shop.as_str());
    let say = |shell: &mut Shell, said: &str| {
        focus_composer(shell);
        shell.type_text(said);
    };

    j.step(
        "the Lead writes a handoff, its chat is cleared, and another desktop starts the next Lead",
    );
    let wrote = write_handoff(&io, &mut j, at, &fifth);
    let promised = clear_with_handoff(&mut shell) && blanked(&mut shell, &fifth);
    say(&mut shell, "E2E_BOUND");
    let (chip, _) = shell.wait(SETTLE, |d| {
        blank(d).is_some_and(|t| staged(t, "docs", &fifth))
    });
    let sixth = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&sixth, "$LEAD_SIX");
    let (bound, _) = shell.wait(START, |d| live(d, &sixth) && blank(d).is_none());
    let (kept, _) = shell.wait(Duration::from_secs(5), |d| {
        tab_of(d, |t| t["key"] == sixth.as_str()).is_some_and(|t| staged(t, "attachments", &fifth))
    });
    focus_composer(&mut shell);
    shell.key("enter");
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_BOUND");
    let got = received(&sandbox, &sixth, "E2E_BOUND", &fifth);
    j.guard(
        "the tab opens that Lead's chat with the doc still attached, and the Lead gets it with the text",
        wrote && promised && chip && bound && kept && got == json!([true]),
        json!({
            "wrote": wrote, "promised": promised, "chip": chip, "bound": bound, "kept": kept,
            "gotDoc": got,
        }),
    );

    j.step("the same, and another tab already shows the next Lead's chat");
    let wrote = write_handoff(&io, &mut j, at, &sixth);
    let promised = clear_with_handoff(&mut shell) && blanked(&mut shell, &sixth);
    say(&mut shell, "E2E_JOINED");
    let (chip, d) = shell.wait(SETTLE, |d| {
        blank(d).is_some_and(|t| staged(t, "docs", &sixth))
    });
    let blank_tab = blank(&d).map(|t| t["id"].clone()).unwrap_or_default();
    let planning = composer_mode(&mut shell, "plan");
    let seventh = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&seventh, "$LEAD_SEVEN");
    let opened = open_lead_tab(&mut shell, &shop, &lead_ws, &seventh);
    let back = shell.click(&format!("tab:1:{blank_tab}"))
        && shell.wait(SETTLE, |d| painted(d, "composer:mode")).0
        && composer_mode(&mut shell, "general");
    let (joined, _) = shell.wait(SETTLE, |d| {
        painted(d, "composer:clear") && blank(d).is_none()
    });
    let (kept, _) = shell.wait(Duration::from_secs(5), |d| {
        tab_of(d, |t| t["key"] == seventh.as_str())
            .is_some_and(|t| staged(t, "attachments", &sixth))
    });
    focus_composer(&mut shell);
    shell.key("enter");
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_JOINED");
    let got = received(&sandbox, &seventh, "E2E_JOINED", &sixth);
    j.guard(
        "that tab takes the doc with the text, and the Lead gets both",
        wrote
            && promised
            && chip
            && planning
            && opened
            && back
            && joined
            && kept
            && got == json!([true]),
        json!({
            "wrote": wrote, "promised": promised, "chip": chip, "planning": planning,
            "opened": opened, "back": back, "joined": joined, "kept": kept, "gotDoc": got,
        }),
    );

    j.step("a send with the doc is refused, the doc is removed, and the text is sent again");
    let wrote = write_handoff(&io, &mut j, at, &seventh);
    let promised = clear_with_handoff(&mut shell) && blanked(&mut shell, &seventh);
    say(&mut shell, "E2E_REMOVED");
    let (chip, _) = shell.wait(SETTLE, |d| {
        blank(d).is_some_and(|t| staged(t, "docs", &seventh))
    });
    let engine = |to: Harness| {
        (io.handle()
            .block_on(client.set_lead_harness(shop.clone(), Some(to))))
        .expect("set_lead_harness")
    };
    shell.link().stalled.store(true, Relaxed);
    engine(Harness::Codex);
    shell.key("enter");
    std::thread::sleep(Duration::from_secs(1));
    shell.link().stalled.store(false, Relaxed);
    let (refused, _) = shell.wait(SETTLE, |d| {
        blank(d).is_some_and(|t| t["view"]["composer"]["error"].is_string())
    });
    engine(Harness::Claude);
    let d = pump(&mut shell, 2);
    let detach = blank(&d)
        .and_then(|t| t["view"]["composer"]["docs"][0]["path"].as_str())
        .map(|path| format!("doc-detach:{path}"))
        .unwrap_or_default();
    let removed = shell.click(&detach)
        && shell
            .wait(SETTLE, |d| {
                blank(d).is_some_and(|t| t["view"]["composer"]["docs"].is_null())
            })
            .0;
    focus_composer(&mut shell);
    shell.key("enter");
    let heard = hearers(&mut shell, &io, &client, &lead_ws, "E2E_REMOVED");
    let eighth = only(&heard, true).map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&eighth, "$LEAD_EIGHT");
    let got = received(&sandbox, &eighth, "E2E_REMOVED", &seventh);
    j.guard(
        "the Lead gets the text without the doc",
        wrote && promised && chip && refused && removed && got == json!([false]),
        json!({
            "wrote": wrote, "promised": promised, "chip": chip, "refused": refused,
            "removed": removed, "gotDoc": got, "heard": brief(&heard),
        }),
    );

    j.step(
        "a chat with a handoff and a draft is cleared on the board, and the draft is sent there",
    );
    let (bound, _) = shell.wait(START, |d| live(d, &eighth));
    let wrote = write_handoff(&io, &mut j, at, &eighth);
    shell.nav(|n, _, cx| n.go(Route::project(&shop), cx));
    let opened = shell.wait(SETTLE, |d| painted(d, "lead-dock")).0
        && shell.click("lead-dock-expand")
        && shell.wait(SETTLE, |d| painted(d, "composer:clear")).0;
    pump(&mut shell, 1);
    type_lines(&mut shell, "E2E_DOCK_DOC one\n- two");
    let promised = clear_with_handoff(&mut shell);
    let (stays, shown) = kept_in_dock(&mut shell, "E2E_DOCK_DOC one\n- two");
    let d = shell.dump();
    let doc = painted_as(&d, "doc-chip:").unwrap_or_default().to_string();
    shell.type_text(" E2E_MORE");
    shell.key("enter");
    let last = next_lead(&mut shell, &eighth);
    j.alias(&last, "$LEAD_NINE");
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_MORE");
    let whole = format!("E2E_DOCK_DOC one\n- two E2E_MORE\n\nRelevant documents:\n- {doc}");
    let got = said_to(&sandbox, &last);
    j.guard(
        "the dock stays open with the draft and the doc, and the next Lead gets exactly both",
        bound
            && wrote
            && opened
            && promised
            && stays
            && doc.ends_with(&handoff_path(&eighth))
            && got == [whole],
        json!({
            "bound": bound, "wrote": wrote, "opened": opened, "promised": promised,
            "staysOpen": stays, "shown": shown, "got": got,
        }),
    );
    shell.quit();

    io.handle().block_on(async {
        j.step("a client asks for a lower mode than the Lead's, then for its own, twice");
        let send = |most| LeadSend {
            text: "E2E_CAPPED".into(),
            docs: vec![],
            prompt_name: None,
            client_message_id: Some("e2e-capped".into()),
            launch: Some(LeadLaunch {
                harness: Harness::Claude,
                model: None,
                effort: None,
                permission_mode: Some(most),
            }),
        };
        let lower = (client.send_to_lead(shop.clone(), send(PermissionMode::Default))).await;
        let none = hears(&client, &last, "E2E_CAPPED").await;
        let own = PermissionMode::BypassPermissions;
        let same = client.send_to_lead(shop.clone(), send(own)).await;
        let again = client.send_to_lead(shop.clone(), send(own)).await;
        arrives(&client, &last, "E2E_CAPPED", SETTLE).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let heard = hears(&client, &last, "E2E_CAPPED").await;
        let reached = |sent: &Result<String, _>| sent.as_ref().is_ok_and(|id| *id == last);
        j.guard(
            "the first is refused and leaves nothing, and the rest arrive as one message",
            lower.as_ref().is_err_and(|e| e.code == "lead_mode_higher")
                && none == 0
                && reached(&same)
                && reached(&again)
                && heard == 1,
            json!({ "lower": lower.map_err(|e| e.code), "afterRefusal": none, "heard": heard }),
        );
    });
    drop(server);
    j.finish();
}
