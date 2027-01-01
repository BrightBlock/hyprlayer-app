use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use gpui::Focusable as _;
use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::models::{LeadLaunch, LeadSend};
use hyprlayer_core::settings::LeadPermissionMode;
use hyprlayer_core::{Harness, Session, SessionEvent, Stage};
use hyprlayer_desktop::features::session::tab::SessionTab;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::tabs::tree::{DOC, Dir, SESSION, TabSpec, WsTabs};
use hyprlayer_e2e::agent_stub::{lines, set_level, update_settings};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::leads::{arrives, count, import, lead_mcp, message_lead, parsed};
use hyprlayer_e2e::{
    Journey, Sandbox, Server, Value, codex_lead_stub, eventually, goal_stub, json, text,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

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
    if lead(&shell.dump())["dock"] == "open" {
        shell.click("lead-dock-minimize");
        shell.wait(SETTLE, |d| lead(d)["dock"] == "closed");
    }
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

fn panel(d: &Value) -> &Value {
    &lead(d)["view"]
}

fn rows(d: &Value) -> impl Iterator<Item = &Value> {
    lead(d)["chat"].as_array().into_iter().flatten()
}

fn composer(d: &Value) -> &Value {
    &panel(d)["composer"]
}

fn open_lead(shell: &mut Shell, project: &str, workstream: &str, session: &str) -> bool {
    shell.nav(|n, _, cx| n.go(Route::workstream(project, workstream), cx));
    shell
        .wait(SETTLE, |d| painted(d, "composer:clear") && live(d, session))
        .0
}

fn expand(shell: &mut Shell) -> bool {
    shell
        .wait(SETTLE, |d| {
            lead(d)["dock"] == "open" || painted(d, "lead-dock-expand")
        })
        .0
        && (lead(&shell.dump())["dock"] == "open" || shell.click("lead-dock-expand"))
        && shell.wait(SETTLE, |d| painted(d, "composer:clear")).0
}

fn live(d: &Value, session: &str) -> bool {
    panel(d)["session"] == session && panel(d)["live"] == true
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
    emptied(shell, old, "") && lead(&shell.dump())["dock"] == "open"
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
        open_board(&mut other, &shop) && open_lead(&mut other, &shop, &lead_ws, &first);
    let confirmed = clear(&mut shell);
    let empty = cleared(&mut shell, &first);
    let other_empty = cleared(&mut other, &first);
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

    j.step("the next message is typed in the panel, which stayed open with the keyboard in it");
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
    let shown = open_lead(&mut shell, &shop, &lead_ws, &second);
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
        "it resumes its conversation, in the panel that shows it",
        shown && stopped && back && same && launches == [false, true],
        json!({ "shown": shown, "stopped": stopped, "back": back, "same": same, "launches": launches }),
    );

    j.step("the chat is cleared mid-turn, twice, with another project's message waiting in it");
    goal_stub::control_for(&sandbox, &second, "hold", "");
    let letter = io.handle().block_on(async {
        client
            .send_chat_message(second.clone(), "E2E_HELD".into(), vec![], None, None, None)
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
        .block_on(client.clear_lead(second.clone()))
        .expect("clear_lead again");
    let third = next_lead_id(&io, &client, &shop, &second);
    j.alias(&third, "$LEAD_THREE");
    let got = io.handle().block_on(async {
        arrives(&client, &third, &letter, START).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        json!({
            "letters": count(&client, &third, &letter).await,
            "heldMessage": hears(&client, &third, "E2E_HELD").await,
            "launches": resumed(&sandbox, &third),
            "oldLaunches": resumed(&sandbox, &second),
        })
    });
    j.guard(
        "the message starts a new Lead, which reads it once and nothing of the old chat",
        confirmed
            && got
                == json!({ "letters": 1, "heldMessage": 0, "launches": [false], "oldLaunches": [false, true] }),
        json!({ "confirmed": confirmed, "got": got }),
    );
    other.quit();

    j.step("a Codex Lead's chat is cleared and messaged from the ask bar");
    let peer = io.handle().block_on(message_lead(&mut j, &client, &orders));
    let on_board = open_board(&mut shell, &orders);
    let opened = expand(&mut shell);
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
        let mut mcp = lead_mcp(&mut j, &sandbox, &third, "$TOKEN_THREE", "").await;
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

fn no_lead_tab(d: &Value, lead: &str) -> bool {
    tabs(d).all(|t| t["key"] != lead && t["title"] != "Lead Engineer")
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

fn blank(d: &Value) -> bool {
    panel(d)["session"].is_null() && panel(d)["unstarted"] == true
}

fn blank_text(d: &Value) -> String {
    match blank(d) {
        true => text(composer(d), "/text"),
        false => String::new(),
    }
}

fn emptied(shell: &mut Shell, old: &str, draft: &str) -> bool {
    shell
        .wait(SETTLE, |d| {
            seated(d).as_deref() != Some(old)
                && blank_text(d) == draft
                && painted(d, "composer:input")
        })
        .0
}

fn focus_lead(shell: &mut Shell) {
    match lead(&shell.dump())["dock"] == "open" {
        true => {
            shell.click("composer:input");
        }
        false => shell.nav(|n, window, cx| {
            if let Some(a) = n.lead_ask(cx) {
                a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
            }
        }),
    }
}

fn focus_composer(shell: &mut Shell) {
    shell.nav(|n, window, cx| {
        let tab = n.active_view().and_then(|v| SessionTab::of(&v));
        if let Some(composer) = tab.and_then(|t| t.read(cx).composer(cx)) {
            composer.update(cx, |c, cx| c.focus(window, cx));
        }
    });
}

fn say_to_lead(shell: &mut Shell, text: &str) {
    focus_lead(shell);
    shell.type_text(text);
    shell.key("enter");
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
        && open_lead(&mut shell, &shop, &lead_ws, &first)
        && open_board(&mut other, &shop)
        && open_lead(&mut other, &shop, &lead_ws, &first);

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
    say_to_lead(&mut other, "E2E_HOLD");
    io.handle()
        .block_on(arrives(&client, &first, "E2E_HOLD", SETTLE));
    say_to_lead(&mut other, "E2E_QUEUED");
    let queued = |d: &Value| (panel(d)["queued"].as_array()).is_some_and(|q| !q.is_empty());
    let (chip, _) = other.wait(SETTLE, queued);
    let file = sandbox.root.join("notes.txt");
    std::fs::write(&file, "notes\n").expect("write the notes");
    let attached = other.click("composer:attach")
        && other
            .wait(SETTLE, |d| painted(d, "composer:attach:files"))
            .0
        && other.click("composer:attach:files");
    other.pick_paths(vec![file.clone()]);
    focus_lead(&mut other);
    other.type_text("E2E_DRAFT");
    let confirmed = clear(&mut shell);
    let empty = cleared(&mut shell, &first);
    let (kept, d) = other.wait(SETTLE, |d| {
        let text = blank_text(d);
        text.contains("E2E_QUEUED") && text.contains("E2E_DRAFT")
    });
    let files = composer(&d)["attachments"].as_array().map_or(0, Vec::len);
    let sent = io
        .handle()
        .block_on(heard_by(&client, &lead_ws, "E2E_QUEUED"));
    j.guard(
        "its unsent text, its queued message and its file stay in its panel, sent to nobody",
        shown && chip && attached && confirmed && empty && kept && files == 1
            && sent.is_empty(),
        json!({
            "shown": shown, "chip": chip, "attached": attached, "confirmed": confirmed, "empty": empty,
            "text": blank_text(&d), "files": files, "sent": brief(&sent),
        }),
    );

    j.step("the desktop that cleared sends first, then the second one sends what it kept");
    say_to_lead(&mut shell, "E2E_FROM_A");
    let from_a = hearers(&mut shell, &io, &client, &lead_ws, "E2E_FROM_A");
    let second = only(&from_a, true)
        .map(|s| s.id.clone())
        .unwrap_or_default();
    j.alias(&second, "$LEAD_TWO");
    other.wait(SETTLE, |d| seated(d).as_deref() == Some(&second));
    focus_lead(&mut other);
    other.key("enter");
    let from_b = hearers(&mut other, &io, &client, &lead_ws, "E2E_QUEUED");
    let (follows, _) = other.wait(SETTLE, |d| live(d, &second) && composer(d)["text"] == "");
    let told = io.handle().block_on(async {
        arrives(&client, &second, "asks permission", SETTLE).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        count(&client, &second, "asks permission").await
    });
    let reached = only(&from_b, true).is_some_and(|s| s.id == second);
    j.guard(
        "both messages reach the one new Lead, once each, and no plain agent starts",
        !second.is_empty() && second != first && reached && follows,
        json!({ "fromA": brief(&from_a), "fromB": brief(&from_b), "follows": follows }),
    );
    j.guard(
        "the new Lead is told once of the permission its agent still waits for",
        told == 1,
        json!({ "told": told }),
    );
    other.quit();
    io.handle().block_on(stop(&client, &child));

    j.step("a message is sent right after Clear, before the server's answer is back");
    let opened = open_lead(&mut shell, &shop, &lead_ws, &second);
    focus_lead(&mut shell);
    shell.type_text("E2E_QUICK");
    let asked = shell.click("composer:clear") && shell.wait(SETTLE, |d| painted(d, CONFIRM)).0;
    shell.link().stalled.store(true, Relaxed);
    let confirmed = asked && shell.click(CONFIRM);
    let clicked = shell.click("composer:send");
    std::thread::sleep(Duration::from_millis(600));
    let held = shell.dump();
    let visible =
        composer(&held)["text"] == "E2E_QUICK" && composer(&held)["sendsAfterClear"] == true;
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
    focus_lead(&mut shell);
    shell.type_text("E2E_UNANSWERED");
    let asked = shell.click("composer:clear") && shell.wait(SETTLE, |d| painted(d, CONFIRM)).0;
    shell.link().stalled.store(true, Relaxed);
    let confirmed = asked && shell.click(CONFIRM) && shell.click("composer:send");
    let (told, d) = shell.wait(SETTLE, |d| {
        composer(d)["text"] == "E2E_UNANSWERED" && composer(d)["error"].is_string()
    });
    let said = composer(&d)["error"].clone();
    shell.link().stalled.store(false, Relaxed);
    let empty = emptied(&mut shell, &third, "E2E_UNANSWERED");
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
    focus_lead(&mut shell);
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

    j.step("a draft is cleared, the Lead is turned off, and the draft is sent");
    let confirmed = keep_draft(&mut shell, "E2E_OFF one\n- two");
    let lead_on = async |j: &mut Journey, on: bool| {
        update_settings(j, &client, |s| {
            let mut lead = s.agent_control.lead();
            lead.enabled = on;
            s.agent_control.lead = Some(lead);
        })
        .await
    };
    io.handle().block_on(lead_on(&mut j, false));
    focus_lead(&mut shell);
    shell.key("enter");
    let (_, d) = shell.wait(SETTLE, |d| composer(d)["error"].is_string());
    let (said, held) = (composer(&d)["error"].clone(), blank_text(&d));
    let off = io.handle().block_on(heard_by(&client, &lead_ws, "E2E_OFF"));
    j.guard(
        "nothing starts, the draft stays, and the panel says how to turn the Lead on",
        confirmed
            && said.to_string().contains("Settings → Lead Engineer")
            && held == "E2E_OFF one\n- two"
            && off.is_empty(),
        json!({ "confirmed": confirmed, "said": said, "draft": held, "heard": brief(&off) }),
    );
    io.handle().block_on(lead_on(&mut j, true));
    focus_lead(&mut shell);
    shell.key("enter");
    let on = hearers(&mut shell, &io, &client, &lead_ws, "E2E_OFF");
    let fifth = only(&on, true).map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&fifth, "$LEAD_FIVE");
    j.guard(
        "once the Lead is on again, the same draft starts the next one",
        said_to(&sandbox, &fifth) == ["E2E_OFF one\n- two"],
        json!({ "heard": brief(&on), "got": said_to(&sandbox, &fifth) }),
    );

    let mut sitting = fifth;
    let opened = expand(&mut shell);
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
    shell.link().watch_replies();
    shell.link().hold_requests("");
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
        shell.key("z");
        let typed = format!("{draft}z");
        let up = up
            && shell
                .wait(SETTLE, |d| lead(d)["composer"] == typed.as_str())
                .0;
        shell.key("backspace");
        let up = up && shell.wait(SETTLE, holds).0;
        shell.click("lead-dock-minimize");
        let down = shell.wait(SETTLE, |d| lead(d)["dock"] == "closed").0;
        went && up && down
    });
    // WHY: force active-list arrival while read_ended is in flight and the new Lead is still running.
    goal_stub::control(&sandbox, "hold", "1");
    shell.link().hold_requests("list_active_sessions");
    shell.link().hold_replies("list_sessions");
    shell.link().take_commands();
    ask(&mut shell, "E2E_BAR");
    let deadline = Instant::now() + SETTLE;
    let (mut list_asked, mut next_id) = (false, String::new());
    while Instant::now() < deadline && !(list_asked && !next_id.is_empty()) {
        let d = shell.wait(Duration::from_millis(50), |_| false).1;
        list_asked |= shell
            .link()
            .take_commands()
            .iter()
            .any(|c| c == "list_sessions");
        if let Some(id) = seated(&d).filter(|id| id != &sitting) {
            next_id = id;
        }
    }
    shell.wait(Duration::from_millis(150), |_| false);
    goal_stub::clear(&sandbox, "hold");
    goal_stub::control(&sandbox, "release", "");
    io.handle().block_on(async {
        let release = sandbox.root.join("goal-control").join("release");
        eventually(SETTLE, || !release.exists()).await;
    });
    shell.link().release_requests();
    let deadline = Instant::now() + SETTLE;
    while !next_id.is_empty()
        && !shell.nav(|n, _, cx| {
            n.sessions.read(cx).current(cx).is_some_and(|rows| {
                rows.iter()
                    .any(|r| r.session.id == next_id && !r.session.working)
            })
        })
        && Instant::now() < deadline
    {
        shell.wait(Duration::from_millis(50), |_| false);
    }
    shell.link().release_replies();
    let next = next_lead(&mut shell, &sitting);
    j.alias(&next, "$LEAD_KEPT");
    let (beside, _) = shell.wait(SETTLE, holds);
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_BAR");
    pump(&mut shell, 1);
    shell.key("enter");
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_KEPT");
    let got = said_to(&sandbox, &next);
    j.guard(
        "the dock starts closed, every way in shows the draft with typing going on at its end, and the new Lead's chat holds it",
        confirmed && closed && ways == [true; 3] && beside && got == ["E2E_BAR", draft],
        json!({
            "confirmed": confirmed, "closed": closed, "ways": ways, "beside": beside, "got": got,
        }),
    );

    j.step(
        "text half typed in the ask bar is left, the app restarts, and the panel is opened twice",
    );
    let minimize = |shell: &mut Shell| {
        shell.click("lead-dock-minimize") && shell.wait(SETTLE, |d| lead(d)["dock"] == "closed").0
    };
    let in_bar = |text: &'static str| move |d: &Value| lead(d)["ask"] == text;
    let folded = minimize(&mut shell);
    focus_lead(&mut shell);
    shell.type_text("E2E_HALF a thought");
    shell.nav(|n, _, cx| n.go(Route::project(&orders), cx));
    let (elsewhere, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock") && in_bar("")(d));
    let switched =
        open_board(&mut shell, &shop) && shell.wait(SETTLE, in_bar("E2E_HALF a thought")).0;
    let mut shell = shell.relaunch(&io, &sandbox);
    let restarted = open_board(&mut shell, &shop)
        && shell.wait(SETTLE, in_bar("E2E_HALF a thought")).0
        && lead(&shell.dump())["dock"] == "closed";
    let lost = RefCell::new(Vec::new());
    let moves = |shell: &mut Shell, typed: &str, whole: &str| {
        let up = shell.click("lead-dock-expand")
            && shell
                .wait(SETTLE, |d| {
                    let held = [&lead(d)["ask"], &lead(d)["composer"]]
                        .iter()
                        .filter(|t| t.as_str().is_some_and(|t| t.contains(typed)))
                        .count();
                    if held != 1 {
                        lost.borrow_mut().push(json!({ "dock": lead(d)["dock"], "bar": lead(d)["ask"], "panel": lead(d)["composer"] }));
                    }
                    lead(d)["dock"] == "open"
                        && lead(d)["composer"] == whole
                        && lead(d)["ask"] == ""
                })
                .0;
        pump(shell, 1);
        shell.type_text("z");
        let ended = format!("{whole}z");
        up && shell
            .wait(SETTLE, |d| lead(d)["composer"] == ended.as_str())
            .0
    };
    let moved = moves(&mut shell, "E2E_HALF", "E2E_HALF a thought");
    let folded = folded && minimize(&mut shell) && in_bar("")(&shell.dump());
    focus_lead(&mut shell);
    shell.type_text("E2E_MORE");
    let joined = moves(&mut shell, "E2E_MORE", "E2E_HALF a thoughtz\nE2E_MORE");
    let mut shell = shell.relaunch(&io, &sandbox);
    let whole = "E2E_HALF a thoughtz\nE2E_MOREz";
    let settled = open_board(&mut shell, &shop)
        && expand(&mut shell)
        && shell
            .wait(SETTLE, |d| {
                lead(d)["composer"] == whole && lead(d)["ask"] == ""
            })
            .0;
    shell.click("composer:input");
    shell.clear_field();
    let (emptied, _) = shell.wait(SETTLE, |d| lead(d)["composer"] == "");
    j.guard(
        "the bar keeps its text across projects and a restart, and opening the panel moves it to the end of the panel's box, cursor last, with neither text lost",
        folded
            && elsewhere
            && switched
            && restarted
            && moved
            && joined
            && lost.borrow().is_empty()
            && settled
            && emptied,
        json!({
            "folded": folded, "elsewhere": elsewhere, "switched": switched, "restarted": restarted,
            "moved": moved, "joined": joined, "lostOnTheWay": *lost.borrow(), "settled": settled, "emptied": emptied,
        }),
    );

    j.step("a draft is kept, and the panel is searched for a way to start another agent");
    let sitting = next;
    let offers = |d: &Value| ["composer:mode", "composer:goal"].map(|id| painted(d, id));
    let bound = offers(&shell.dump());
    let kept = keep_draft(&mut shell, "E2E_MODE");
    let before = shell.dump();
    let empty = offers(&before);
    shell.key("shift-tab");
    let d = pump(&mut shell, 1);
    let mode = [&before, &d].map(|d| composer(d)["stage"].clone());
    j.guard(
        "it offers no mode, and no goal before a Lead sits",
        kept && !bound[0] && empty == [false, false] && mode == ["general", "general"],
        json!({ "kept": kept, "modeAndGoalWithLead": bound, "withNone": empty, "mode": mode }),
    );
    focus_lead(&mut shell);
    shell.key("enter");
    let next = next_lead(&mut shell, &sitting);
    j.alias(&next, "$LEAD_MODE");
    let sent = hearers(&mut shell, &io, &client, &lead_ws, "E2E_MODE");
    let to_lead = only(&sent, true).is_some_and(|s| s.id == next);
    let cleared_again = clear(&mut shell) && cleared(&mut shell, &next);
    let sitting = next;
    j.guard(
        "what is sent there reaches the next Lead",
        to_lead && cleared_again,
        json!({ "heard": brief(&sent), "clearedAgain": cleared_again }),
    );

    j.step("the Lead is asked from the ask bar, cleared with nothing typed, and asked again in the panel");
    goal_stub::control(&sandbox, "slow-exit", "");
    ask(&mut shell, "E2E_FIRST");
    let first_again = next_lead(&mut shell, &sitting);
    goal_stub::clear(&sandbox, "slow-exit");
    j.alias(&first_again, "$LEAD_FIRST");
    pump(&mut shell, 2);
    let confirmed = clear(&mut shell);
    let steps = RefCell::new(Vec::new());
    let (empty, _) = shell.wait(SETTLE, |d| {
        let header = &lead(d)["header"];
        let now = json!({
            "oldChat": panel(d)["session"] == first_again.as_str(),
            "reply": header["reply"].is_string(),
            "age": header["age"].is_string(),
            "ended": rows(d).any(|r| r["kind"] == "exit"),
            "dock": lead(d)["dock"],
        });
        let mut steps = steps.borrow_mut();
        if steps.last() != Some(&now) {
            steps.push(now);
        }
        blank(d)
    });
    let steps = steps.into_inner();
    // WHY: on a slow machine the clear can land before the first look, so only the empty state is seen.
    let straight = [true, false]
        .map(|old| json!({ "oldChat": old, "reply": old, "age": old, "ended": false, "dock": "open" }))
        .ends_with(&steps);
    let wrong_steps = if straight { Vec::new() } else { steps };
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
        "the panel goes from the old chat to the empty one in one step, and the keyboard is in it before and after the next Lead starts",
        confirmed && empty && straight && typed && lead(&d)["ask"] == "",
        json!({
            "confirmed": confirmed, "wrongSteps": wrong_steps, "composer": lead(&d)["composer"],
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
                tabs(d).count() == count + 1 && fresh(d).is_some() && painted(d, "composer:mode")
            })
            .0
}

fn fresh(d: &Value) -> Option<&Value> {
    tabs(d).find(|t| t["kind"] == "session" && t["key"].is_null() && t["view"]["unstarted"] == true)
}

async fn start_beside(client: &RpcClient, workstream: &str) -> String {
    let (session, _, stream, events) = client
        .start_stage_session_stream(
            workstream.to_string(),
            Stage::General,
            String::new(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        )
        .await
        .expect("start_stage_session");
    (client.launch_and_converse(session.id.clone()).await).expect("launch_and_converse");
    let _ = client.cancel_stream(stream).await;
    drop(events);
    session.id
}

fn open_beside(shell: &mut Shell, workstream: &str, agent: &str) -> bool {
    shell.nav(|n, _, cx| n.select_agent_tab(workstream, agent, "E2E beside", cx));
    shell
        .wait(SETTLE, |d| {
            d["shell"]["route"]["workstream"] == workstream
                && tab_keys(d).iter().any(|k| k == agent)
                && painted(d, "composer:input")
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

fn staged(d: &Value, list: &str, lead: &str) -> bool {
    (composer(d)[list].as_array().into_iter().flatten()).any(|doc| {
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
    let beside = io.handle().block_on(start_beside(&client, &lead_ws));
    j.alias(&beside, "$BESIDE");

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
        j.step(&format!(
            "a new agent tab beside an ordinary agent in the Lead's workstream: {case}"
        ));
        setting(&mut j, set);
        let opened = open_lead(&mut shell, &shop, &lead_ws, &first);
        let picked = pick_mode(&mut shell, runs);
        let lead_hint = composer(&shell.dump())["hint"].clone();
        if stopped {
            io.handle().block_on(stop(&client, &first));
            shell.wait(SETTLE, |d| !live(d, &first));
        }
        let added = open_beside(&mut shell, &lead_ws, &beside) && new_agent_tab(&mut shell);
        let d = pump(&mut shell, 2);
        let shown = mode(&d);
        let tab_hint = fresh(&d).map(|t| t["view"]["composer"]["hint"].clone());
        let hints = json!([lead_hint, tab_hint.unwrap_or_default()]);
        let said = format!("E2E_TAB_{}_{stopped}", runs.to_uppercase());
        send_typed(&mut shell, &said);
        let heard = hearers(&mut shell, &io, &client, &lead_ws, &said);
        let agent = only(&heard, false).cloned();
        let id = agent.as_ref().map(|s| s.id.clone()).unwrap_or_default();
        j.alias(&id, format!("$AGENT_{}_{stopped}", runs.to_uppercase()));
        let (runs_there, d) = shell.wait(SETTLE, |d| {
            tabs(d).any(|t| t["key"] == id.as_str() && t["view"]["live"] == true)
        });
        let no_lead = no_lead_tab(&d, &first);
        let ran = modes_run(&sandbox, &id);
        j.guard(
            "it starts its own agent in the mode its bar showed, the Lead hears nothing, and no tab is the Lead",
            on_board
                && listed
                && opened
                && picked
                && added
                && runs_there
                && no_lead
                && ran.len() == 1
                && json!(ran[0]) == shown
                && mode(&d) == shown,
            json!({
                "opened": opened, "picked": picked, "added": added, "runsThere": runs_there, "noLeadTab": no_lead,
                "shown": shown, "ran": ran, "after": mode(&d), "heard": brief(&heard),
            }),
        );
        j.guard(
            "only the Lead's panel says to ask the Lead",
            hints == json!([LEAD_HINT, null]),
            json!({ "panelAndNewTab": hints }),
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
    let (open, _) = shell.wait(SETTLE, |d| {
        tab_keys(d).contains(&id) && no_lead_tab(d, &first)
    });
    j.guard(
        "that engine runs the agent",
        added && menu && picked && open && agent.is_some_and(|s| s.harness == Harness::Codex),
        json!({ "added": added, "menu": menu, "picked": picked, "open": open, "heard": brief(&heard) }),
    );

    j.step("the chat is cleared while another desktop has a draft in it");
    setting(&mut j, PermissionMode::Default);
    io.handle().block_on(message_lead(&mut j, &client, &shop));
    let mut other = Shell::open_as(&io, &sandbox, "w2", |c| c);
    let opened = open_lead(&mut shell, &shop, &lead_ws, &first)
        && open_board(&mut other, &shop)
        && open_lead(&mut other, &shop, &lead_ws, &first);
    focus_lead(&mut other);
    other.type_text("E2E_RACE");
    let confirmed = clear(&mut shell);
    let empty = cleared(&mut shell, &first) && emptied(&mut other, &first, "E2E_RACE");
    pump(&mut shell, 3);
    let open = lead(&shell.dump())["dock"] == "open";
    let stays = blank_text(&pump(&mut other, 1)) == "E2E_RACE";
    j.guard(
        "the panel stays open in both, on the draft where one was typed",
        opened && confirmed && empty && open && stays,
        json!({
            "opened": opened, "confirmed": confirmed, "empty": empty, "open": open,
            "stays": stays,
        }),
    );

    j.step("one desktop starts the next Lead and raises its mode, while the other's link is slow");
    let before = mode(&other.dump());
    other.link().stalled.store(true, Relaxed);
    say_to_lead(&mut shell, "E2E_NEXT");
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
    focus_lead(&mut other);
    other.key("enter");
    std::thread::sleep(Duration::from_secs(2));
    other.link().stalled.store(false, Relaxed);
    let keeps = |d: &Value| {
        let kept = composer(d)["text"] == "E2E_RACE" && composer(d)["error"].is_string();
        kept.then(|| composer(d)["error"].clone())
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

    j.step("the other desktop's emptied panel catches up");
    let (follows, d) = other.wait(SETTLE, |d| {
        live(d, &second) && mode(d) == "bypassPermissions"
    });
    let kept = keeps(&d).is_some();
    let lowered = pick_mode(&mut other, "default");
    let (agrees, _) = shell.wait(SETTLE, |d| mode(d) == "default");
    focus_lead(&mut other);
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
    let empty = cleared(&mut shell, &second) && cleared(&mut other, &second);
    let third = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&third, "$LEAD_THREE");
    let moved = open_board(&mut shell, &shop)
        && shell
            .wait(START, |d| seated(d).as_deref() == Some(&third))
            .0
        && open_lead(&mut shell, &shop, &lead_ws, &third);
    io.handle().block_on(stop(&client, &third));
    let moved = moved && shell.wait(SETTLE, |d| !live(d, &third)).0;
    let mut other = other.reopen_as(&io, &sandbox, "w2", |c| c);
    other.nav(|n, _, cx| n.go(Route::workstream(&shop, &lead_ws), cx));
    let (follows, d) = other.wait(SETTLE, |d| {
        panel(d)["session"] == third.as_str() && mode(d) == "bypassPermissions"
    });
    say_to_lead(&mut other, "E2E_STOPPED");
    let heard = hearers(&mut other, &io, &client, &lead_ws, "E2E_STOPPED");
    let ran = modes_run(&sandbox, &third);
    j.guard(
        "the panel opens the stopped Lead's chat after a restart, and that Lead runs again as shown",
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
    let shown = open_lead(&mut shell, &shop, &lead_ws, &third);
    focus_lead(&mut shell);
    shell.type_text("E2E_DROPPED");
    let confirmed = shown && clear(&mut shell);
    let empty = emptied(&mut shell, &third, "E2E_DROPPED") && cleared(&mut other, &third);
    focus_lead(&mut shell);
    shell.link().stalled.store(true, Relaxed);
    shell.key("enter");
    let got = hearers(&mut shell, &io, &client, &lead_ws, "E2E_DROPPED");
    let fourth = only(&got, true).map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&fourth, "$LEAD_FOUR");
    shell.link().cut(true);
    shell.link().stalled.store(false, Relaxed);
    let typed = |d: &Value| composer(d)["text"] == "E2E_DROPPED";
    let (failed, _) = shell.wait(SETTLE, |d| typed(d) && composer(d)["error"].is_string());
    shell.link().cut(false);
    let (follows, d) = shell.wait(SETTLE, |d| live(d, &fourth));
    let kept = typed(&d);
    pump(&mut shell, 2);
    focus_lead(&mut shell);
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

    other.quit();

    let at = (&sandbox, &*client, shop.as_str());
    let say = |shell: &mut Shell, said: &str| {
        focus_lead(shell);
        shell.type_text(said);
    };

    j.step(
        "the Lead writes a handoff, its chat is cleared, and another desktop starts the next Lead",
    );
    let wrote = write_handoff(&io, &mut j, at, &fourth);
    say(&mut shell, "E2E_BOUND");
    let promised = clear_with_handoff(&mut shell) && emptied(&mut shell, &fourth, "E2E_BOUND");
    let (chip, _) = shell.wait(SETTLE, |d| staged(d, "docs", &fourth));
    let fifth = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&fifth, "$LEAD_FIVE");
    let (bound, _) = shell.wait(START, |d| live(d, &fifth));
    let (kept, _) = shell.wait(Duration::from_secs(5), |d| {
        staged(d, "attachments", &fourth)
    });
    focus_lead(&mut shell);
    shell.key("enter");
    hearers(&mut shell, &io, &client, &lead_ws, "E2E_BOUND");
    let got = received(&sandbox, &fifth, "E2E_BOUND", &fourth);
    j.guard(
        "the panel opens that Lead's chat with the doc still attached, and the Lead gets it with the text",
        wrote && promised && chip && bound && kept && got == json!([true]),
        json!({
            "wrote": wrote, "promised": promised, "chip": chip, "bound": bound, "kept": kept,
            "gotDoc": got,
        }),
    );

    j.step("a send with the doc is refused, the doc is removed, and the text is sent again");
    let wrote = write_handoff(&io, &mut j, at, &fifth);
    say(&mut shell, "E2E_REMOVED");
    let promised = clear_with_handoff(&mut shell) && emptied(&mut shell, &fifth, "E2E_REMOVED");
    let (chip, _) = shell.wait(SETTLE, |d| staged(d, "docs", &fifth));
    let engine = |to: Harness| {
        (io.handle()
            .block_on(client.set_lead_harness(shop.clone(), Some(to))))
        .expect("set_lead_harness")
    };
    focus_lead(&mut shell);
    shell.link().stalled.store(true, Relaxed);
    engine(Harness::Codex);
    shell.key("enter");
    std::thread::sleep(Duration::from_secs(1));
    shell.link().stalled.store(false, Relaxed);
    let (refused, _) = shell.wait(SETTLE, |d| blank(d) && composer(d)["error"].is_string());
    engine(Harness::Claude);
    let d = pump(&mut shell, 2);
    let detach = composer(&d)["docs"][0]["path"]
        .as_str()
        .map(|path| format!("doc-detach:{path}"))
        .unwrap_or_default();
    let removed = shell.click(&detach)
        && shell
            .wait(SETTLE, |d| blank(d) && composer(d)["docs"].is_null())
            .0;
    focus_lead(&mut shell);
    shell.key("enter");
    let heard = hearers(&mut shell, &io, &client, &lead_ws, "E2E_REMOVED");
    let sixth = only(&heard, true).map(|s| s.id.clone()).unwrap_or_default();
    j.alias(&sixth, "$LEAD_SIX");
    let got = received(&sandbox, &sixth, "E2E_REMOVED", &fifth);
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
    let (bound, _) = shell.wait(START, |d| live(d, &sixth));
    let wrote = write_handoff(&io, &mut j, at, &sixth);
    let opened = expand(&mut shell);
    pump(&mut shell, 1);
    shell.click("composer:input");
    type_lines(&mut shell, "E2E_DOCK_DOC one\n- two");
    let promised = clear_with_handoff(&mut shell);
    let (stays, shown) = kept_in_dock(&mut shell, "E2E_DOCK_DOC one\n- two");
    let d = shell.dump();
    let doc = painted_as(&d, "doc-chip:").unwrap_or_default().to_string();
    shell.type_text(" E2E_MORE");
    shell.key("enter");
    let last = next_lead(&mut shell, &sixth);
    j.alias(&last, "$LEAD_SEVEN");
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
            && doc.ends_with(&handoff_path(&sixth))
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

fn create_in_checkout(shell: &mut Shell, title: &str) -> (bool, Value) {
    let form = |d: &Value| d["shell"]["createWorkstream"].clone();
    let opened =
        shell.chord("ws.new").1 && shell.wait(SETTLE, |d| painted(d, "create-branch:main")).0;
    shell.click("create-title");
    shell.type_text(title);
    let picked = shell.click("create-branch:main")
        && shell.wait(SETTLE, |d| painted(d, "create-where:here")).0
        && shell.click("create-where:here");
    let (ready, d) = shell.wait(SETTLE, |d| {
        form(d)["place"] == "here" && form(d)["primary"]["enabled"] == true
    });
    let asked = form(&d);
    let submitted = shell.click("create-submit");
    let (made, d) = shell.wait(SETTLE, |d| {
        form(d).is_null() && d["shell"]["route"]["workstream"].is_string()
    });
    let seen = json!({
        "opened": opened, "picked": picked, "ready": ready, "submitted": submitted, "made": made,
        "mode": asked["mode"], "hint": asked["hint"], "error": form(&d)["error"],
    });
    (made, seen)
}

fn at_home(shell: &mut Shell) -> bool {
    if lead(&shell.dump())["dock"] == "open" {
        shell.click("lead-dock-minimize");
        shell.wait(SETTLE, |d| lead(d)["dock"] == "closed");
    }
    shell.chord("nav.dashboard");
    shell
        .wait(SETTLE, |d| d["shell"]["route"]["page"] == "home")
        .0
}

fn lead_tabs(shell: &mut Shell, leads: &[&str]) -> usize {
    let leads: Vec<String> = leads.iter().map(|id| id.to_string()).collect();
    shell.nav(move |n, _, _| {
        (n.state.tabs.values())
            .flat_map(|ws| {
                let archived = ws.archived.iter().map(|a| &a.spec);
                ws.tabs.iter().map(|t| &t.spec).chain(archived)
            })
            .filter(|s| {
                s.title == "Lead Engineer" || s.key.as_ref().is_some_and(|k| leads.contains(k))
            })
            .count()
    })
}

fn picked_in_search(shell: &mut Shell, query: &str, hit: &str) -> bool {
    shell.chord("search.open");
    shell.type_text(query);
    shell.wait(SETTLE, |d| painted(d, hit)).0 && shell.click(hit)
}

fn picked_in_sessions(shell: &mut Shell, row: &str) -> bool {
    shell.click("status-sessions") && shell.wait(SETTLE, |d| painted(d, row)).0 && shell.click(row)
}

fn comes_in(shell: &mut Shell, session: &str, go: impl FnOnce(&mut Shell) -> bool) -> Value {
    let before = shell.dump()["shell"]["back"].as_i64().unwrap_or_default();
    let went = go(shell);
    let (mut page, mut folded) = (false, false);
    let mut watch = |d: &Value| {
        let route = &d["shell"]["route"];
        page |= route["workstream"].is_string();
        folded |= route["page"] == "board" && lead(d)["dock"] != "open";
    };
    for _ in 0..4 {
        watch(&shell.dump());
        shell.next_frames(1);
    }
    let (shown, d) = shell.wait(SETTLE, |d| {
        panel(d)["session"] == session && painted(d, "composer:input")
    });
    watch(&d);
    watch(&pump(shell, 1));
    shell.key("z");
    let (typed, d) = shell.wait(Duration::from_secs(5), |d| composer(d)["text"] == "z");
    shell.key("backspace");
    json!({
        "went": went, "shown": shown, "sawPage": page, "sawFolded": folded, "keyboardInPanel": typed,
        "stepsInBack": d["shell"]["back"].as_i64().unwrap_or_default() - before,
        "leadTabs": lead_tabs(shell, &[session]),
    })
}

fn came(steps: i64) -> Value {
    json!({
        "went": true, "shown": true, "sawPage": false, "sawFolded": false, "keyboardInPanel": true,
        "stepsInBack": steps, "leadTabs": 0,
    })
}

#[test]
fn gpui_lead_ways_in() {
    let io = Io::start();
    #[cfg(feature = "render-capture")]
    if let Ok(dir) = std::env::var("HYPRLAYER_CAPTURE_SEARCH") {
        capture::run(&io, std::path::Path::new(&dir));
        return;
    }
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_LEAD_POST_WAIT_MS", "500");
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(&codex_home).expect("the user's codex home");
    std::fs::write(codex_home.join("auth.json"), "{}").expect("auth.json");
    let mut j = Journey::new("gpui_lead_ways_in", &sandbox);
    let repo = sandbox.fixture_repo("shop", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let (shop, orders) = io.handle().block_on(async {
        let shop = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        let orders = import(&mut j, &client, &sandbox, "orders").await;
        set_level(&mut j, &client, AgentControlLevel::Full).await;
        (shop, orders)
    });
    let mut shell = Shell::open(&io, &sandbox);

    j.step("before the first message, lead.open focuses the ask box on the board and from a workstream");
    at_home(&mut shell);
    shell.chord("lead.open");
    let home_stays = pump(&mut shell, 1)["shell"]["route"]["page"] == "home";
    let orders_board = open_board(&mut shell, &orders);
    shell.chord("view.toggleLeadPanel");
    let (panel_hidden, _) = shell.wait(SETTLE, |d| lead(d)["panel"] == false);
    shell.chord("lead.open");
    shell.type_text("a");
    let (board_focused, d_board) = shell.wait(Duration::from_secs(5), |d| lead(d)["ask"] == "a");
    let board_clean =
        board_focused && lead(&d_board)["dock"] == "closed" && lead(&d_board)["panel"] == false;
    shell.chord("lead.open");
    shell.type_text("b");
    let (twice_focused, d_twice) = shell.wait(Duration::from_secs(5), |d| lead(d)["ask"] == "ab");
    let twice_clean = twice_focused && lead(&d_twice)["dock"] == "closed";
    shell.chord("view.toggleLeadPanel");
    shell.wait(SETTLE, |d| lead(d)["panel"] == true);
    shell.chord("search.open");
    let (search_open, _) = shell.wait(SETTLE, |d| !d["shell"]["overlay"].is_null());
    shell.chord("lead.open");
    let overlay_kept = search_open && !pump(&mut shell, 1)["shell"]["overlay"].is_null();
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    shell.chord("ws.new");
    let (dialog_open, _) = shell.wait(SETTLE, |d| !d["shell"]["createWorkstream"].is_null());
    shell.chord("lead.open");
    let dialog_kept = dialog_open && !pump(&mut shell, 1)["shell"]["createWorkstream"].is_null();
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["createWorkstream"].is_null());
    let fresh = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &orders, "Fresh check").await;
        text(&view, "/item/id")
    });
    j.alias(&fresh, "$FRESH_WS");
    shell.nav({
        let orders = orders.clone();
        let fresh = fresh.clone();
        move |n, _, cx| n.go(Route::workstream(&orders, &fresh), cx)
    });
    let (ws_ready, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == fresh.as_str() && painted(d, "composer:input")
    });
    focus_composer(&mut shell);
    shell.type_text("draft");
    let (draft_typed, _) = shell.wait(Duration::from_secs(5), |d| {
        tabs(d).any(|t| t["view"]["composer"]["text"] == "draft")
    });
    shell.chord("lead.open");
    shell.type_text("c");
    let (from_ws_focused, d_ws) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["route"]["page"] == "board"
            && d["shell"]["route"]["project"] == orders.as_str()
            && lead(d)["ask"] == "abc"
    });
    let from_ws_clean =
        from_ws_focused && lead(&d_ws)["dock"] == "closed" && lead_tabs(&mut shell, &[]) == 0;
    shell.chord("nav.back");
    let (back_draft, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == fresh.as_str()
            && tabs(d).any(|t| t["view"]["composer"]["text"] == "draft")
    });
    shell.chord("lead.open");
    shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["route"]["page"] == "board" && lead(d)["ask"] == "abc"
    });
    for _ in 0..3 {
        shell.key("backspace");
    }
    shell.wait(SETTLE, |d| lead(d)["ask"] == "");
    io.handle()
        .block_on(client.archive_workstream(fresh, true))
        .expect("archive fresh workstream");
    j.guard(
        "with no project open it does nothing, on a fresh project it focuses the ask box without opening an empty panel or disturbing overlays or drafts",
        home_stays
            && orders_board
            && panel_hidden
            && board_clean
            && twice_clean
            && overlay_kept
            && dialog_kept
            && ws_ready
            && draft_typed
            && from_ws_clean
            && back_draft,
        json!({
            "homeStays": home_stays, "panelHidden": panel_hidden, "board": board_clean,
            "twice": twice_clean, "overlayKept": overlay_kept, "dialogKept": dialog_kept,
            "fromWorkstream": from_ws_clean, "backDraft": back_draft,
        }),
    );

    let on_board = open_board(&mut shell, &shop);
    let first = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&first, "$LEAD_ONE");
    let (listed, d) = shell.wait(START, |d| seated(d).as_deref() == Some(&first));
    let lead_ws = text(lead(&d), "/workstream");
    j.alias(&lead_ws, "$LEAD_WS");

    j.step("a My checkout workstream is made in the dialog, beside the Lead's");
    let (made, seen) = create_in_checkout(&mut shell, "E2E checkout");
    let mine = text(&shell.dump(), "/shell/route/workstream");
    j.alias(&mine, "$MINE");
    let places = io
        .handle()
        .block_on(client.list_workstreams(shop.clone(), false));
    let places: Vec<Value> = (places.expect("list_workstreams").into_iter())
        .map(|w| json!({ "title": w.item.title, "lead": w.item.lead, "mode": w.item.worktree_mode, "folder": w.item.worktree_path == shop }))
        .collect();
    j.guard(
        "both work in the project's main folder, and the new one opens",
        on_board && listed && made && mine != lead_ws,
        json!({ "form": seen, "workstreams": places }),
    );

    j.step("every way in to the Lead is taken from another page");
    let beside = io.handle().block_on(start_beside(&client, &lead_ws));
    j.alias(&beside, "$BESIDE");
    let by_workstream = format!("search:workstream:{lead_ws}");
    let by_agent = format!("search:agent:{first}");
    let row = format!("projects-lead:{shop}");
    let listed_row = format!("sessions:{first}");
    let mut ways = serde_json::Map::new();
    at_home(&mut shell);
    let way = comes_in(&mut shell, &first, |s| {
        picked_in_search(s, "Lead", &by_workstream)
    });
    ways.insert("search, its workstream".into(), way);
    at_home(&mut shell);
    let way = comes_in(&mut shell, &first, |s| {
        picked_in_search(s, "Lead", &by_agent)
    });
    ways.insert("search, its chat".into(), way);
    at_home(&mut shell);
    let way = comes_in(&mut shell, &first, |s| {
        hyprlayer_desktop::notify::click_workstream(&lead_ws);
        s.wait(SETTLE, |d| d["shell"]["route"]["page"] != "home").0
    });
    ways.insert("a notification".into(), way);
    at_home(&mut shell);
    let recent = format!("dashboard:recent:{lead_ws}");
    shell.wait(SETTLE, |d| painted(d, &recent));
    let way = comes_in(&mut shell, &first, |s| s.click(&recent));
    ways.insert("its row on Home".into(), way);
    at_home(&mut shell);
    let elsewhere = open_board(&mut shell, &orders);
    let way = comes_in(&mut shell, &first, |s| {
        picked_in_search(s, "Lead", &by_agent)
    });
    ways.insert("search, from another project's board".into(), way);
    at_home(&mut shell);
    let elsewhere = elsewhere && open_board(&mut shell, &orders);
    let way = comes_in(&mut shell, &first, |s| {
        hyprlayer_desktop::notify::click_workstream(&lead_ws);
        s.wait(SETTLE, |d| d["shell"]["route"]["project"] == shop.as_str())
            .0
    });
    ways.insert("a notification, from another project's board".into(), way);
    at_home(&mut shell);
    shell.set_visible(false);
    let way = comes_in(&mut shell, &first, |s| {
        hyprlayer_desktop::notify::click_workstream(&lead_ws);
        let moved = s.wait(SETTLE, |d| d["shell"]["route"]["page"] != "home").0;
        s.set_visible(true);
        moved
    });
    ways.insert("a notification, with the window hidden".into(), way);
    at_home(&mut shell);
    shell.nav(|n, _, cx| n.go(Route::workstream(&shop, &mine), cx));
    shell.wait(SETTLE, |d| painted(d, &row));
    let way = comes_in(&mut shell, &first, |s| s.click(&row));
    ways.insert("its row in the sidebar".into(), way);
    let way = comes_in(&mut shell, &first, |s| s.click(&row));
    ways.insert("its row, a second time".into(), way);
    at_home(&mut shell);
    shell.nav(|n, _, cx| n.go(Route::workstream(&shop, &mine), cx));
    let way = comes_in(&mut shell, &first, |s| s.chord("lead.open").1);
    ways.insert("the shortcut, from a workstream".into(), way);
    shell.chord("lead.open");
    let (returned, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == mine.as_str()
    });
    ways.insert(
        "the shortcut, back to the workstream".into(),
        json!(returned),
    );
    at_home(&mut shell);
    let there = open_beside(&mut shell, &lead_ws, &beside);
    let way = comes_in(&mut shell, &first, |s| picked_in_sessions(s, &listed_row));
    ways.insert("the sessions list, from an agent beside it".into(), way);
    shell.click(&row);
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    let way = comes_in(&mut shell, &first, |s| s.chord("nav.back").1);
    ways.insert("back".into(), way);
    at_home(&mut shell);
    let way = comes_in(&mut shell, &first, |s| {
        s.nav(|n, _, cx| {
            n.go(Route::workstream(&shop, &lead_ws), cx);
            n.go(Route::workstream(&shop, &lead_ws), cx);
        });
        true
    });
    ways.insert("its page as a route, twice in a row".into(), way);
    let steps = |way: &str| match way {
        "its row, a second time" => 0,
        "back" => -1,
        _ => 1,
    };
    let all = ways.iter().all(|(way, seen)| match way.as_str() {
        "the shortcut, back to the workstream" => *seen == json!(true),
        _ => *seen == came(steps(way)),
    });
    j.guard(
        "each ends on the board with the panel open on its chat and the keyboard in it, and none flashes",
        there && elsewhere && all,
        json!({ "agentOpened": there, "elsewhere": elsewhere, "ways": ways }),
    );

    j.step("an agent beside the Lead is opened from the panel, and its tab is closed");
    shell.click(&row);
    shell.wait(SETTLE, |d| live(d, &first));
    let agent_row = format!("sessions:{beside}");
    let before = shell.dump()["shell"]["back"].clone();
    let went = picked_in_sessions(&mut shell, &agent_row);
    let (page, d) = shell.wait(SETTLE, |d| tab_keys(d) == [beside.clone()]);
    let titles: Vec<Value> = tabs(&d).map(|t| t["key"].clone()).collect();
    shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.key("y");
    let (typed, _) = shell.wait(Duration::from_secs(5), |d| {
        tabs(d).any(|t| t["view"]["composer"]["text"] == "y")
    });
    shell.key("backspace");
    let closed = shell.chord("tab.close").1;
    let (board, d) = shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == "board");
    let reopened = shell.chord("tab.reopen").1;
    let after = pump(&mut shell, 1);
    j.guard(
        "it has a page of its own, which ends with its last tab, and nothing brings a Lead tab",
        went && page
            && typed
            && closed
            && board
            && titles == [json!(beside)]
            && d["shell"]["back"] == before
            && after["shell"]["route"]["page"] == "board"
            && lead_tabs(&mut shell, &[&first]) == 0,
        json!({
            "went": went, "page": page, "typed": typed, "tabs": titles, "closed": closed, "board": board,
            "reopenTaken": reopened,
        }),
    );

    j.step("a terminal is left open beside the Lead, and the panel lists it");
    let term =
        shell.nav(|n, _, cx| n.open_tab(&lead_ws, TabSpec::keyed(DOC, "E2E.md", "E2E doc"), cx));
    let own = shell.wait(SETTLE, |d| tabs(d).count() == 1).0;
    shell.click(&row);
    shell.wait(SETTLE, |d| live(d, &first));
    let tab_row = format!("sessions:tab:{}", term.unwrap_or_default());
    let went = picked_in_sessions(&mut shell, &tab_row);
    let (back_there, _) = shell.wait(SETTLE, |d| tabs(d).any(|t| t["key"] == "E2E.md"));
    j.guard(
        "its row opens the page it is on",
        own && went && back_there,
        json!({ "alone": own, "went": went, "opened": back_there }),
    );

    j.step("a past Lead's chat is read while a newer one sits");
    shell.click(&row);
    shell.wait(SETTLE, |d| live(d, &first));
    focus_lead(&mut shell);
    let old_gone = clear(&mut shell) && cleared(&mut shell, &first);
    shell.nav({
        let shop = shop.clone();
        let mine = mine.clone();
        move |n, _, cx| n.go(Route::workstream(&shop, &mine), cx)
    });
    let (left_cleared, _) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == mine.as_str()
    });
    shell.chord("lead.open");
    shell.type_text("k");
    let (cleared_ask, d_cleared_ask) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["route"]["page"] == "board" && lead(d)["ask"] == "k"
    });
    let cleared_focus = left_cleared && cleared_ask && lead(&d_cleared_ask)["dock"] == "closed";
    shell.key("backspace");
    shell.wait(SETTLE, |d| lead(d)["ask"] == "");
    ask(&mut shell, "E2E_NEWER");
    let second = next_lead(&mut shell, &first);
    j.alias(&second, "$LEAD_TWO");
    focus_lead(&mut shell);
    shell.type_text("E2E_KEEP");
    at_home(&mut shell);
    let way = comes_in(&mut shell, &first, |s| {
        s.nav(|n, _, cx| n.select_agent_tab(&lead_ws, &first, "Lead Engineer", cx));
        true
    });
    let d = shell.dump();
    let notice = painted(&d, "lead-replaced:open") && panel(&d)["past"] == true;
    let to_current = shell.click("lead-replaced:open");
    let (current, d) = shell.wait(SETTLE, |d| {
        panel(d)["session"] == second.as_str() && panel(d)["past"] == false
    });
    j.guard(
        "it shows in the panel with the notice, whose button goes to the newer one and its draft",
        old_gone
            && cleared_focus
            && way == came(1)
            && notice
            && to_current
            && current
            && composer(&d)["text"] == "E2E_KEEP"
            && lead_tabs(&mut shell, &[&first, &second]) == 0,
        json!({
            "cleared": old_gone, "clearedFocus": cleared_focus, "way": way, "notice": notice,
            "toCurrent": current, "draft": composer(&d)["text"],
        }),
    );

    j.step("search tells projects apart across Leads, agents, duplicate names and hidden model matches");
    let orders_lead = io.handle().block_on(async {
        client
            .set_lead_harness(orders.clone(), Some(Harness::Codex))
            .await
            .expect("set_lead_harness");
        message_lead(&mut j, &client, &orders).await
    });
    j.alias(&orders_lead, "$ORDERS_LEAD");
    let (orders_ws, titled_ws, titled_agent, untitled_agent, acme_ws, beta_ws) =
        io.handle().block_on(async {
            let mut orders_ws = String::new();
            eventually(START, || {
                let c = client.clone();
                let o = orders.clone();
                let found = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(c.list_workstreams(o, false))
                })
                .ok()
                .and_then(|list| list.into_iter().find(|w| w.item.lead).map(|w| w.item.id));
                if let Some(id) = found {
                    orders_ws = id;
                    true
                } else {
                    false
                }
            })
            .await;
            let titled_view = create_workstream(
                &mut j,
                &client,
                &shop,
                "Investigate checkout discount rounding across multi-currency gift orders",
            )
            .await;
            let titled_ws = text(&titled_view, "/item/id");
            let (val_sess, _, val_stream, val_events) = client
                .start_stage_session_stream(
                    titled_ws.clone(),
                    Stage::Validate,
                    String::new(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        model: Some("claude-opus-5-6".into()),
                        ..StreamStartOpts::default()
                    },
                )
                .await
                .expect("start validate session");
            client
                .launch_and_converse(val_sess.id.clone())
                .await
                .expect("launch validate session");
            client
                .set_session_title(val_sess.id.clone(), Some("Audit checkout totals".into()))
                .await
                .expect("set_session_title");
            let _ = client.cancel_stream(val_stream).await;
            drop(val_events);
            let (gen_sess, _, gen_stream, gen_events) = client
                .start_stage_session_stream(
                    mine.clone(),
                    Stage::General,
                    String::new(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        model: Some("claude-opus-5-6".into()),
                        ..StreamStartOpts::default()
                    },
                )
                .await
                .expect("start general session");
            client
                .launch_and_converse(gen_sess.id.clone())
                .await
                .expect("launch general session");
            let _ = client.cancel_stream(gen_stream).await;
            drop(gen_events);
            let untitled_agent = gen_sess.id;
            let acme = import(&mut j, &client, &sandbox, "acme/dup").await;
            let beta = import(&mut j, &client, &sandbox, "beta/dup").await;
            let acme_view = create_workstream(&mut j, &client, &acme, "Acme check").await;
            let beta_view = create_workstream(&mut j, &client, &beta, "Beta check").await;
            (
                orders_ws,
                titled_ws,
                val_sess.id,
                untitled_agent,
                text(&acme_view, "/item/id"),
                text(&beta_view, "/item/id"),
            )
        });
    j.alias(&orders_ws, "$ORDERS_LEAD_WS");
    j.alias(&titled_ws, "$LONG_WS");
    j.alias(&titled_agent, "$TITLED_AGENT");
    j.alias(&untitled_agent, "$UNTITLED_AGENT");
    j.alias(&acme_ws, "$ACME_WS");
    j.alias(&beta_ws, "$BETA_WS");

    let search_rows = |shell: &mut Shell, query: &str, ready: &str| -> Vec<Value> {
        shell.chord("search.open");
        shell.type_text(query);
        let (_, d) = shell.wait(SETTLE, |d| {
            d["shell"]["overlay"]["hits"]
                .as_array()
                .is_some_and(|h| h.iter().any(|k| k == ready))
        });
        let rows = d["shell"]["overlay"]["rows"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        shell.key("escape");
        let _ = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
        rows
    };
    let row_by_key = |rows: &[Value], key: &str| -> Option<Value> {
        rows.iter().find(|r| r["key"] == key).cloned()
    };
    let first_in_group = |rows: &[Value], group: &str| -> Option<String> {
        rows.iter()
            .find(|r| r["group"] == group)
            .and_then(|r| r["key"].as_str().map(str::to_string))
    };

    let shop_lead_ws_key = format!("search:workstream:{lead_ws}");
    let orders_lead_ws_key = format!("search:workstream:{orders_ws}");
    let shop_lead_agent_key = format!("search:agent:{second}");
    let orders_lead_agent_key = format!("search:agent:{orders_lead}");
    let titled_agent_key = format!("search:agent:{titled_agent}");
    let untitled_agent_key = format!("search:agent:{untitled_agent}");
    let acme_ws_key = format!("search:workstream:{acme_ws}");
    let beta_ws_key = format!("search:workstream:{beta_ws}");

    let lead_rows = search_rows(&mut shell, "lead", &orders_lead_agent_key);
    let open_lead_action = row_by_key(&lead_rows, "search:command:lead.open");
    let shop_ws_row = row_by_key(&lead_rows, &shop_lead_ws_key);
    let orders_ws_row = row_by_key(&lead_rows, &orders_lead_ws_key);
    let shop_agent_row = row_by_key(&lead_rows, &shop_lead_agent_key);
    let orders_agent_row = row_by_key(&lead_rows, &orders_lead_agent_key);
    let lead_distinct = open_lead_action.as_ref().is_some_and(|r| {
        r["title"] == "Open Lead Engineer"
            && r["project"] == "shop"
            && r["detail"].is_null()
            && r["stage"].is_null()
    }) && shop_ws_row.as_ref().is_some_and(|r| {
        r["title"] == "Lead Engineer"
            && r["project"] == "shop"
            && r["detail"] == "main"
            && r["stage"] == "General"
    }) && orders_ws_row.as_ref().is_some_and(|r| {
        r["title"] == "Lead Engineer"
            && r["project"] == "orders"
            && r["detail"] == "main"
            && r["stage"] == "General"
    }) && shop_agent_row.as_ref().is_some_and(|r| {
        r["title"] == "Lead Engineer"
            && r["project"] == "shop"
            && r["detail"].is_null()
            && r["stage"] == "General"
            && r["provider"] == "Claude Code"
    }) && orders_agent_row.as_ref().is_some_and(|r| {
        r["title"] == "Lead Engineer"
            && r["project"] == "orders"
            && r["detail"].is_null()
            && r["stage"] == "General"
            && r["provider"] == "Codex"
    });

    let lead_orders = search_rows(&mut shell, "lead orders", &orders_lead_agent_key);
    let orders_lead_q = search_rows(&mut shell, "orders lead", &orders_lead_agent_key);
    let shop_lead_q = search_rows(&mut shell, "shop lead", &shop_lead_agent_key);
    let ranked = first_in_group(&lead_orders, "Workstreams").as_deref()
        == Some(orders_lead_ws_key.as_str())
        && first_in_group(&lead_orders, "Agents").as_deref()
            == Some(orders_lead_agent_key.as_str())
        && first_in_group(&orders_lead_q, "Workstreams").as_deref()
            == Some(orders_lead_ws_key.as_str())
        && first_in_group(&orders_lead_q, "Agents").as_deref()
            == Some(orders_lead_agent_key.as_str())
        && first_in_group(&shop_lead_q, "Workstreams").as_deref()
            == Some(shop_lead_ws_key.as_str())
        && first_in_group(&shop_lead_q, "Agents").as_deref() == Some(shop_lead_agent_key.as_str());

    let titled_rows = search_rows(&mut shell, "Audit checkout", &titled_agent_key);
    let titled_row = row_by_key(&titled_rows, &titled_agent_key);
    let titled_ok = titled_row.as_ref().is_some_and(|r| {
        r["title"] == "Audit checkout totals"
            && r["project"] == "shop"
            && r["detail"].is_null()
            && r["stage"] == "Validate"
            && r["provider"] == "Claude Code"
    });

    let model_rows = search_rows(&mut shell, "stub-model", &orders_lead_agent_key);
    let model_row = row_by_key(&model_rows, &orders_lead_agent_key);
    let model_ok = model_row.as_ref().is_some_and(|r| {
        r["title"] == "Lead Engineer"
            && r["project"] == "orders"
            && r["detail"].is_null()
            && r["stage"] == "General"
            && r["provider"] == "Codex"
    }) && row_by_key(&model_rows, &shop_lead_agent_key).is_none();

    let fallback_rows = search_rows(&mut shell, "E2E checkout", &untitled_agent_key);
    let fallback_row = row_by_key(&fallback_rows, &untitled_agent_key);
    let fallback_ok = fallback_row.as_ref().is_some_and(|r| {
        r["title"] == "E2E checkout"
            && r["project"] == "shop"
            && r["detail"].is_null()
            && r["stage"] == "General"
            && r["provider"] == "Claude Code"
    });

    let dup_rows = search_rows(&mut shell, "dup", &beta_ws_key);
    let acme_row = row_by_key(&dup_rows, &acme_ws_key);
    let beta_row = row_by_key(&dup_rows, &beta_ws_key);
    let beta_only = search_rows(&mut shell, "beta check", &beta_ws_key);
    let dups_ok = acme_row
        .as_ref()
        .is_some_and(|r| r["project"] == "acme/dup")
        && beta_row
            .as_ref()
            .is_some_and(|r| r["project"] == "beta/dup")
        && first_in_group(&beta_only, "Workstreams").as_deref() == Some(beta_ws_key.as_str());

    let long_ws_key = format!("search:workstream:{titled_ws}");
    shell.chord("search.open");
    shell.type_text("shop");
    let _ = shell.wait(SETTLE, |d| {
        painted(d, &format!("{long_ws_key}:project"))
            && painted(d, &format!("{shop_lead_ws_key}:project"))
            && painted(d, &format!("{shop_lead_agent_key}:project"))
            && painted(d, &format!("{titled_agent_key}:stage"))
    });
    let lead_ws_proj = shell.bounds_of(&format!("{shop_lead_ws_key}:project"));
    let long_ws_proj = shell.bounds_of(&format!("{long_ws_key}:project"));
    let long_ws_stage = shell.bounds_of(&format!("{long_ws_key}:stage"));
    let val_agent_stage = shell.bounds_of(&format!("{titled_agent_key}:stage"));
    let agent_proj = shell.bounds_of(&format!("{shop_lead_agent_key}:project"));
    shell.key("escape");
    let _ = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    let layout_ok = match (
        lead_ws_proj,
        long_ws_proj,
        long_ws_stage,
        val_agent_stage,
        agent_proj,
    ) {
        (Some(lp), Some(wp), Some(ws), Some(vs), Some(ap)) => {
            f32::from(wp.size.width) > 0.0
                && f32::from(ws.size.width) > 0.0
                && (f32::from(wp.size.width) - f32::from(lp.size.width)).abs() < 1.0
                && (f32::from(ws.size.width) - f32::from(vs.size.width)).abs() < 1.0
                && (f32::from(wp.right()) - f32::from(lp.right())).abs() < 1.0
                && (f32::from(ap.right()) - f32::from(lp.right())).abs() < 1.0
        }
        _ => false,
    };

    j.guard(
        "search names each result's project, disambiguates duplicates, ranks either word order and matches agents by title, fallback and model",
        lead_distinct && ranked && titled_ok && model_ok && fallback_ok && dups_ok && layout_ok,
        json!({
            "leadDistinct": lead_distinct,
            "openLead": open_lead_action,
            "shopWs": shop_ws_row,
            "ordersWs": orders_ws_row,
            "shopAgent": shop_agent_row,
            "ordersAgent": orders_agent_row,
            "ranked": ranked,
            "titledOk": titled_ok,
            "titledRow": titled_row,
            "modelOk": model_ok,
            "modelRow": model_row,
            "fallbackOk": fallback_ok,
            "fallbackRow": fallback_row,
            "dupsOk": dups_ok,
            "layoutOk": layout_ok,
            "acmeProject": acme_row.as_ref().map(|r| r["project"].clone()),
            "betaProject": beta_row.as_ref().map(|r| r["project"].clone()),
        }),
    );

    j.step("the past Lead is read from the sessions list and left again, twice each way");
    let backs = [
        "lead-replaced:open",
        "lead-replaced:open",
        row.as_str(),
        row.as_str(),
    ];
    let lefts: Vec<Value> = (backs.iter())
        .map(|back| {
            let read = picked_in_sessions(&mut shell, &listed_row)
                && shell
                    .wait(SETTLE, |d| {
                        panel(d)["session"] == first.as_str() && painted(d, "lead-replaced:open")
                    })
                    .0;
            pump(&mut shell, 1);
            let left = shell.click(back)
                && shell
                    .wait(SETTLE, |d| {
                        panel(d)["session"] == second.as_str() && panel(d)["past"] == false
                    })
                    .0;
            pump(&mut shell, 1);
            let text = format!("{}z", text(composer(&shell.dump()), "/text"));
            shell.key("z");
            let (typed, _) = shell.wait(Duration::from_secs(5), |d| {
                composer(d)["text"] == text.as_str()
            });
            json!({ "read": read, "left": left, "typed": typed })
        })
        .collect();
    let landed = json!({ "read": true, "left": true, "typed": true });
    j.guard(
        "by its button or the sidebar row, typing lands in the current Lead's draft with no click",
        lefts.iter().all(|l| *l == landed),
        json!({ "byButton": lefts[..2], "bySidebarRow": lefts[2..] }),
    );

    j.step("the chat just cleared is read before any new Lead starts");
    let draft = text(composer(&shell.dump()), "/text");
    let second_gone = clear(&mut shell) && emptied(&mut shell, &second, &draft);
    let picked = picked_in_sessions(&mut shell, &format!("sessions:{second}"));
    let (read, d) = shell.wait(SETTLE, |d| {
        panel(d)["session"] == second.as_str() && lead(d)["reply"].is_string()
    });
    let notice = painted(&d, "lead-replaced:open");
    let header = text(lead(&d), "/reply").starts_with("counter is");
    let ended = rows(&d).any(|r| r["kind"] == "exit");
    let unseated = seated(&d).is_none();
    let back = shell.click("lead-replaced:open")
        && shell
            .wait(SETTLE, |d| {
                panel(d)["past"] == false && blank_text(d) == draft
            })
            .0;
    pump(&mut shell, 1);
    shell.key("z");
    let (typed, _) = shell.wait(Duration::from_secs(5), |d| {
        blank_text(d) == format!("{draft}z")
    });
    j.guard(
        "it says only that it was replaced, its header shows its own reply, and the button goes back to the draft",
        second_gone && picked && read && unseated && notice && !ended && header && back && typed,
        json!({
            "cleared": second_gone, "picked": picked, "read": read, "noLeadYet": unseated,
            "notice": notice, "saysEnded": ended, "header": header, "back": back, "typed": typed,
        }),
    );

    j.step("the Lead is turned off, asked from the panel and the ask bar, and turned on again");
    let lead_on = async |j: &mut Journey, on: bool| {
        update_settings(j, &client, |s| {
            let mut lead = s.agent_control.lead();
            lead.enabled = on;
            s.agent_control.lead = Some(lead);
        })
        .await
    };
    io.handle().block_on(lead_on(&mut j, false));
    shell.key("enter");
    let (panel_said, _) = shell.wait(SETTLE, |d| composer(d)["error"].is_string());
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| lead(d)["dock"] == "closed");
    ask(&mut shell, "E2E_BAR");
    let (bar_said, d) = shell.wait(SETTLE, |d| lead(d)["error"].is_object());
    let code = lead(&d)["error"]["code"].clone();
    io.handle().block_on(lead_on(&mut j, true));
    let (bar_clear, d) = shell.wait(SETTLE, |d| lead(d)["error"].is_null());
    let bar_text = lead(&d)["ask"].clone();
    let opened = shell.click("lead-dock-expand");
    let (panel_clear, _) = shell.wait(SETTLE, |d| {
        blank_text(d) == format!("{draft}z\nE2E_BAR")
            && composer(d)["error"].is_null()
            && lead(d)["ask"] == ""
    });
    j.guard(
        "both say it is off, and stop saying so once it is on, with their texts kept",
        panel_said
            && bar_said
            && code == "lead_disabled"
            && bar_clear
            && bar_text == "E2E_BAR"
            && opened
            && panel_clear,
        json!({
            "panelSaid": panel_said, "barSaid": code, "barClear": bar_clear, "barText": bar_text,
            "opened": opened, "panelClear": panel_clear,
        }),
    );
    shell.quit();
    drop(server);
    j.finish();
}

type SavedTabs = std::collections::BTreeMap<String, WsTabs>;

fn edit_saved(config: &std::path::Path, edit: impl FnOnce(&mut SavedTabs)) {
    let file = config.join("native-client-state.json");
    let mut saved: Value =
        serde_json::from_slice(&std::fs::read(&file).expect("the client state")).expect("json");
    let mut hosts = saved["hosts"].as_object_mut().into_iter().flatten();
    if let Some((_, host)) = hosts.next() {
        let mut tabs = serde_json::from_value(host["tabs"].clone()).expect("saved tabs");
        edit(&mut tabs);
        host["tabs"] = json!(tabs);
    }
    std::fs::write(&file, saved.to_string()).expect("write the client state");
}

fn saved(config: &std::path::Path) -> Value {
    let read = |name: &str| -> Value {
        std::fs::read(config.join(name))
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    };
    let host = |file: &Value| {
        (file["hosts"].as_object().into_iter().flatten())
            .map(|(_, host)| host["tabs"].clone())
            .next()
            .unwrap_or_default()
    };
    json!({ "tabs": host(&read("native-client-state.json")), "drafts": read("native-drafts.json") })
}

fn draft_there(config: &std::path::Path, key: &str, text: &str) {
    let file = config.join("native-drafts.json");
    let mut drafts: Value = std::fs::read(&file)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_else(|| json!({}));
    drafts[key] = json!(text);
    std::fs::write(file, drafts.to_string()).expect("write the drafts");
}

#[test]
fn gpui_lead_tab_moves() {
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_LEAD_POST_WAIT_MS", "500");
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_lead_tab_moves", &sandbox);
    let repo = sandbox.fixture_repo("shop", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let shop = io.handle().block_on(async {
        let shop = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        set_level(&mut j, &client, AgentControlLevel::Full).await;
        shop
    });
    let mut shell = Shell::open(&io, &sandbox);
    open_board(&mut shell, &shop);
    let first = io.handle().block_on(message_lead(&mut j, &client, &shop));
    j.alias(&first, "$LEAD_ONE");
    let (_, d) = shell.wait(START, |d| seated(d).as_deref() == Some(&first));
    let lead_ws = text(lead(&d), "/workstream");
    j.alias(&lead_ws, "$LEAD_WS");
    let (left, right) = io.handle().block_on(async {
        (
            start_beside(&client, &lead_ws).await,
            start_beside(&client, &lead_ws).await,
        )
    });
    j.alias(&left, "$LEFT");
    j.alias(&right, "$RIGHT");
    shell.wait(SETTLE, |d| panel(d)["session"].is_null());
    let host = hyprlayer_client::hosts::server_name(&sandbox.root.join("proxy"));
    let keep = |config: &std::path::Path| {
        edit_saved(config, |all| {
            all.retain(|ws, _| !ws.contains(&lead_ws));
            let mut old = WsTabs::blank();
            old.open(
                TabSpec::keyed(SESSION, &first, "Lead Engineer").with_doc("notes/E2E.md", "doc"),
            );
            old.open(TabSpec::keyed(SESSION, &left, "Left"));
            let emptied = old.append(TabSpec::agent("Lead Engineer"));
            old.split(Dir::Row, TabSpec::keyed(SESSION, &right, "Right"));
            all.insert(lead_ws.clone(), old);
            draft_there(config, &format!("{host}/{first}"), "E2E_OLD one\n- two");
            draft_there(
                config,
                &format!("{host}/tab:{lead_ws}:{emptied}"),
                "E2E_EMPTIED",
            );
        });
    };

    j.step(
        "an older version's Lead tabs wait while the server is away, then while it lists no Leads",
    );
    shell.link().cut(true);
    let mut shell = shell.reopen_after(&io, &sandbox, keep);
    let config = shell
        .tour_file()
        .parent()
        .expect("the config dir")
        .to_path_buf();
    pump(&mut shell, 3);
    let before = saved(&config);
    shell
        .link()
        .replace_text("\"liveChildren\"", "\"liveChildrex\"");
    shell.link().cut(false);
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &format!("projects:{shop}")));
    shell.nav(|n, _, cx| n.select_agent_tab(&lead_ws, &right, "Right", cx));
    let d = pump(&mut shell, 3);
    let no_leads = lead(&d).is_null();
    let drawn: Vec<Value> = (d["painted"].as_array().into_iter().flatten())
        .filter(|id| id.as_str().is_some_and(|id| id.starts_with("tab:")))
        .cloned()
        .collect();
    let kept = |state: &Value| {
        let drafts = state["drafts"].to_string();
        drafts.contains("E2E_OLD one\\n- two") && drafts.contains("E2E_EMPTIED")
    };
    let waits = kept(&before) && kept(&saved(&config));
    j.guard(
        "no page draws them, and their drafts stay on disk",
        listed && no_leads && drawn.is_empty() && waits,
        json!({ "listed": listed, "noLeads": no_leads, "drawn": drawn, "draftsKept": waits }),
    );

    j.step("the Leads are listed");
    shell.link().clear_replace_text();
    shell.link().cut(true);
    pump(&mut shell, 1);
    shell.link().cut(false);
    let shape = |d: &Value| -> Vec<Vec<Value>> {
        (d["shell"]["tabs"]["panes"].as_array().into_iter().flatten())
            .map(|p| {
                let tabs = p["tabs"].as_array().into_iter().flatten();
                tabs.map(|t| t["key"].clone()).collect()
            })
            .collect()
    };
    let split = [vec![json!(left)], vec![json!(right)]];
    let (beside, d) = shell.wait(SETTLE, |d| shape(d) == split);
    let none = lead_tabs(&mut shell, &[&first]);
    let on_page = d["shell"]["route"]["workstream"] == lead_ws.as_str();
    j.guard(
        "the page keeps both ordinary agents, each in its pane, and no Lead tab",
        beside && none == 0 && on_page,
        json!({ "panes": shape(&d), "leadTabs": none, "onPage": on_page }),
    );
    let opened = open_lead(&mut shell, &shop, &lead_ws, &first);
    let (_, d) = shell.wait(SETTLE, |d| composer(d)["text"] != "");
    let draft = text(composer(&d), "/text");
    let whole = draft.contains("E2E_OLD one\n- two") && draft.contains("E2E_EMPTIED");
    let doc = d.to_string().contains("notes/E2E.md");
    j.guard(
        "the panel holds both drafts and the attached doc",
        opened && whole && doc,
        json!({ "opened": opened, "draft": draft, "doc": doc }),
    );

    j.step("the app starts again, twice");
    pump(&mut shell, 2);
    let moved = saved(&config);
    let mut shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, &format!("projects:{shop}")));
    pump(&mut shell, 3);
    let again = saved(&config);
    let mut shell = shell.reopen(&io, &sandbox);
    let opened = open_board(&mut shell, &shop) && open_lead(&mut shell, &shop, &lead_ws, &first);
    let (same, d) = shell.wait(SETTLE, |d| composer(d)["text"] == draft.as_str());
    let here = |state: &Value| (state["tabs"][&lead_ws].clone(), state["drafts"].clone());
    j.guard(
        "nothing moves a second time",
        opened && same && here(&moved) == here(&again) && here(&moved) == here(&saved(&config)),
        json!({
            "opened": opened, "draft": composer(&d)["text"],
            "sameFile": here(&moved) == here(&again),
        }),
    );
    shell.quit();
    drop(server);
    j.finish();
}

#[cfg(feature = "render-capture")]
mod capture {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use gpui::{AppContext as _, Entity, HeadlessAppContext, WindowHandle, px, size};
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
    use hyprlayer_core::settings::LeadPermissionMode;
    use hyprlayer_core::{Harness, Stage};
    use hyprlayer_desktop::appearance::VoltTone;
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::io::Io;
    use hyprlayer_desktop::keymap;
    use hyprlayer_desktop::navigation::Route;
    use hyprlayer_desktop::shell;
    use hyprlayer_e2e::agent_stub::{set_level, update_settings};
    use hyprlayer_e2e::desktop::painted;
    use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
    use hyprlayer_e2e::leads::{import, message_lead};
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{
        Journey, Sandbox, Server, Value, agy_stub, codex_lead_stub, goal_stub, text,
    };
    use hyprlayer_server::streams::StreamStartOpts;

    use super::SETTLE;

    fn headless_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        {
            std::sync::Arc::new(gpui_apple::AppleTextSystem::new())
        }
        #[cfg(not(target_os = "macos"))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    struct CaptureShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        _proxy: Proxy,
    }

    impl CaptureShell {
        fn open(io: &Io, sandbox: &Sandbox) -> Self {
            let proxy_dir = sandbox.root.join("capture-proxy");
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            let dir = sandbox.root.join("capture-profile");
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = Config {
                setup_gate: false,
                ..Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare capture profile")
            };
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io = io.clone();
            let window = cx
                .open_window(size(px(1180.0), px(720.0)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            cx.run_until_parked();
            Self {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                _proxy: proxy,
            }
        }

        fn dump(&mut self) -> Value {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            self.cx.run_until_parked();
            let desktop = self.desktop.clone();
            self.cx.read_entity(&desktop, |d, cx| d.dump(cx))
        }

        fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + within;
            loop {
                let d = self.dump();
                if done(&d) {
                    return d;
                }
                assert!(Instant::now() < deadline, "capture wait timed out");
                std::thread::sleep(Duration::from_millis(50));
                self.cx.advance_clock(Duration::from_millis(50));
            }
        }

        fn set_volt(&mut self, tone: VoltTone) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(|a| a.set_volt_tone(tone), cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn open_search(&mut self, query: &str, down_steps: usize) {
            use gpui::Focusable as _;
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            let action = (keymap::command("search.open").expect("search.open").action)();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                nav.read(cx).focus_handle(cx).focus(window, cx);
                window.dispatch_action(action, cx);
            });
            self.cx.run_until_parked();
            self.wait(SETTLE, |d| painted(d, "search"));
            for ch in query.chars() {
                let ks = gpui::Keystroke {
                    key: ch.to_string(),
                    key_char: Some(ch.to_string()),
                    ..Default::default()
                };
                let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(ks, cx);
                });
                self.cx.run_until_parked();
            }
            let down = gpui::Keystroke::parse("down").expect("down keystroke");
            for _ in 0..down_steps {
                let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(down.clone(), cx);
                });
                self.cx.run_until_parked();
            }
            self.dump();
        }

        fn save(&mut self, out_dir: &Path, name: &str) {
            self.dump();
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            std::fs::create_dir_all(out_dir).expect("create screenshot dir");
            image
                .save(out_dir.join(format!("{name}.png")))
                .expect("save screenshot png");
        }
    }

    pub fn run(io: &Io, out_dir: &Path) {
        let mut sandbox = Sandbox::new();
        sandbox.set_env("HYPRLAYER_LEAD_POST_WAIT_MS", "500");
        goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
        codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
        agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
        let codex_home = sandbox.home.join(".codex");
        std::fs::create_dir_all(&codex_home).expect("codex home");
        std::fs::write(codex_home.join("auth.json"), "{}").expect("auth.json");
        let mut j = Journey::new("gpui_search_capture", &sandbox);
        let repo = sandbox.fixture_repo("storefront", &[("README.md", "# storefront\n")]);
        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();
        let (storefront, fulfillment, last_agent) = io.handle().block_on(async {
            let storefront = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
            let fulfillment = import(&mut j, &client, &sandbox, "fulfillment").await;
            set_level(&mut j, &client, AgentControlLevel::Full).await;
            update_settings(&mut j, &client, |s| {
                let mut lead = s.agent_control.lead();
                lead.permission_mode = LeadPermissionMode(Some(PermissionMode::BypassPermissions));
                s.agent_control.lead = Some(lead);
            })
            .await;
            client
                .set_lead_harness(fulfillment.clone(), Some(Harness::Codex))
                .await
                .expect("set_lead_harness");
            let _ = message_lead(&mut j, &client, &storefront).await;
            let _ = message_lead(&mut j, &client, &fulfillment).await;
            let long_ws = text(
                &create_workstream(
                    &mut j,
                    &client,
                    &storefront,
                    "Investigate lead conversion discount rounding across multi-currency gift orders",
                )
                .await,
                "/item/id",
            );
            let ful_ws = text(
                &create_workstream(&mut j, &client, &fulfillment, "Order sync").await,
                "/item/id",
            );
            let start = |ws: String, stage: Stage, harness: Harness, title: &str| {
                let client = client.clone();
                let title = title.to_string();
                async move {
                    let (sess, _, stream, events) = client
                        .start_stage_session_stream(
                            ws,
                            stage,
                            String::new(),
                            vec![],
                            StreamStartOpts {
                                harness: Some(harness),
                                ..StreamStartOpts::default()
                            },
                        )
                        .await
                        .expect("start_stage_session_stream");
                    client
                        .launch_and_converse(sess.id.clone())
                        .await
                        .expect("launch_and_converse");
                    client
                        .set_session_title(sess.id.clone(), Some(title))
                        .await
                        .expect("set_session_title");
                    let _ = client.cancel_stream(stream).await;
                    drop(events);
                    sess.id
                }
            };
            let _ = start(
                long_ws,
                Stage::Validate,
                Harness::Claude,
                "Review misleading lead totals",
            )
            .await;
            let last_agent = start(
                ful_ws,
                Stage::Implement,
                Harness::Antigravity,
                "Lead times on product pages",
            )
            .await;
            (storefront, fulfillment, last_agent)
        });

        let mut shell = CaptureShell::open(io, &sandbox);
        shell.wait(SETTLE, |d| painted(d, &format!("projects:{fulfillment}")));
        let nav = shell
            .cx
            .read_entity(&shell.desktop, |d, _| d.navigation.clone());
        let _ = shell.cx.update_window(shell.window.into(), |_, _, cx| {
            nav.update(cx, |n, cx| n.go(Route::project(&storefront), cx));
        });
        shell.wait(SETTLE, |d| painted(d, "lead-dock"));
        shell.set_volt(VoltTone::Dark);
        shell.open_search("lead", 6);
        let target = format!("search:agent:{last_agent}");
        shell.wait(SETTLE, |d| painted(d, &target));
        shell.save(out_dir, "search-dark");
        shell.set_volt(VoltTone::Light);
        shell.wait(SETTLE, |d| painted(d, &target));
        shell.save(out_dir, "search-light");
        drop(server);
    }
}
