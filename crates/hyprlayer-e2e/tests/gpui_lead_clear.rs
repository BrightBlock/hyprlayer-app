use std::time::Duration;

use gpui::Focusable as _;
use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::settings::LeadPermissionMode;
use hyprlayer_core::{Harness, Session, SessionEvent};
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
    let sitting = async || {
        (client.list_leads().await)
            .expect("list_leads")
            .into_iter()
            .find(|l| l.project_path == project)
            .and_then(|l| l.session_id)
            .filter(|id| id != old)
    };
    io.handle().block_on(async {
        let deadline = tokio::time::Instant::now() + START;
        loop {
            match sitting().await {
                Some(id) => return id,
                None if tokio::time::Instant::now() > deadline => return String::new(),
                None => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    })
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
