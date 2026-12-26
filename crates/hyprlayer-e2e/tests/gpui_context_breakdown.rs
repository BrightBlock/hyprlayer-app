use std::time::Duration;

use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(1);
const POPOVER: &str = "status:ctx:popover";

fn category(id: Option<&str>, name: &str, tokens: u32, kind: &str) -> Value {
    json!({ "id": id, "name": name, "tokens": tokens, "kind": kind, "color": "inactive" })
}

fn first_reply() -> Value {
    json!({
        "categories": [
            category(Some("system_prompt"), "System prompt", 3_200, "used"),
            category(Some("messages"), "Messages", 18_200, "used"),
            category(Some("free_space"), "Free space", 978_600, "free"),
        ],
        "totalTokens": 21_400,
        "maxTokens": 1_000_000,
        "percentage": 2,
    })
}

fn second_reply(cwd: &str) -> Value {
    let tool = |server: &str, name: &str, tokens: u32, loaded: bool| {
        json!({
            "name": format!("mcp__{server}__{name}"),
            "serverName": server,
            "tokens": tokens,
            "isLoaded": loaded,
        })
    };
    json!({
        "categories": [
            category(Some("system_prompt"), "System prompt", 3_200, "used"),
            category(Some("system_tools"), "System tools", 14_300, "used"),
            category(Some("mcp_tools"), "MCP tools", 2_400, "used"),
            category(Some("mcp_tools_deferred"), "MCP tools (deferred)", 9_000, "deferred"),
            category(Some("memory_files"), "Memory files", 5_000, "used"),
            category(Some("skills"), "Skills", 4_000, "used"),
            category(None, "Borrowed notes", 1_000, "used"),
            category(Some("messages"), "Messages", 24_000, "used"),
            category(Some("free_space"), "Free space", 313_100, "free"),
            category(Some("autocompact_buffer"), "Autocompact buffer", 33_000, "buffer"),
            category(Some("tomorrow"), "Tomorrow's kind", 7, "tomorrow"),
        ],
        "totalTokens": 53_900,
        "maxTokens": 400_000,
        "percentage": 13,
        "gridRows": [[{ "color": "inactive" }]],
        "memoryFiles": [
            { "path": format!("{cwd}/CLAUDE.md"), "type": "Project", "tokens": 3_500 },
            { "path": "/elsewhere/notes.md", "type": "User", "tokens": 1_500 },
        ],
        "mcpTools": [
            tool("calendar", "list_events", 1_500, true),
            tool("calendar", "find_time", 500, true),
            tool("tracker", "read_ticket", 400, true),
            tool("tracker", "write_ticket", 9_000, false),
        ],
        "skills": {
            "skillFrontmatter": [
                { "name": "tidy-changelog", "source": "user", "tokens": 1_000 },
                { "name": "plan-release", "source": "user", "tokens": 2_000 },
            ],
        },
    })
}

fn context(d: &Value) -> &Value {
    &d["shell"]["controls"]["context"]
}

fn breakdown(d: &Value) -> &Value {
    &d["shell"]["controls"]["breakdown"]
}

fn row<'a>(d: &'a Value, name: &str) -> Option<&'a Value> {
    breakdown(d)["rows"]
        .as_array()?
        .iter()
        .find(|row| row["name"] == name)
}

fn rows(d: &Value) -> Vec<String> {
    let shown = |row: &Value| {
        let cell = |key: &str| row[key].as_str().unwrap_or("-").to_string();
        let mark = match row["open"].as_bool() {
            Some(true) => "v ",
            Some(false) => "> ",
            None => "",
        };
        format!(
            "{}{mark}{} | {} | {} | {}",
            "  ".repeat(row["depth"].as_u64().unwrap_or(0) as usize),
            cell("name"),
            cell("tokens"),
            cell("share"),
            cell("kind"),
        )
    };
    (breakdown(d)["rows"].as_array().into_iter().flatten())
        .map(shown)
        .collect()
}

fn asks(sandbox: &Sandbox, session: &str) -> usize {
    let log = sandbox
        .root
        .join("goal-control")
        .join(session)
        .join("stdin.log");
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("get_context_usage"))
        .count()
}

fn start(io: &Io, client: &RpcClient, j: &mut Journey, ws: &str, alias: &str) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_FIRST".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    j.alias(&session.id, alias);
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

fn say(shell: &mut Shell, text: &str) {
    shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.click("composer:input");
    shell.type_text(text);
    shell.key("enter");
}

fn show(shell: &mut Shell, project: &str, ws: &str, session: &str) {
    shell.nav(|nav, _, cx| {
        nav.go(Route::workstream(project, ws), cx);
        nav.select_agent_tab(ws, session, "Agent", cx);
    });
    shell.wait(SETTLE, |d| d["session"]["id"] == session);
}

fn at_rest(d: &Value, users: usize) -> bool {
    let s = &d["session"];
    let sent = (s["kinds"].as_array().into_iter().flatten())
        .filter(|kind| *kind == "user")
        .count();
    sent == users && s["streaming"] == false
}

fn board_tip(shell: &mut Shell, project: &str, session: &str) -> Vec<String> {
    shell.nav(|nav, _, cx| nav.go(Route::project(project), cx));
    shell.wait(SETTLE, |d| painted(d, "board-view-table"));
    shell.click("board-view-table");
    shell.wait(SETTLE, |d| painted(d, "table-rows-agents"));
    shell.click("table-rows-agents");
    let (_, d) = shell.wait(SETTLE, |d| {
        painted_like(d, "table-context:", session).is_some()
    });
    painted_like(&d, "table-context:", session).map_or_else(Vec::new, |id| shell.hover_tips(&id))
}

fn painted_like(d: &Value, prefix: &str, needle: &str) -> Option<String> {
    (d["painted"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .find(|id| id.starts_with(prefix) && id.contains(needle))
        .map(str::to_string)
}

#[test]
fn gpui_context_breakdown() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_context_breakdown", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let rt = io.handle();
    let project = rt.block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = rt.block_on(create_workstream(&mut j, &client, &project, "Measured"));
    let ws = text(&created, "/item/id");
    let cwd = text(&created, "/item/worktreePath");
    j.alias(&ws, "$WS");

    j.step("a first turn whose claude reports a 1M window");
    goal_stub::control(&sandbox, "usage", "21400 1000000");
    goal_stub::control(&sandbox, "context", &first_reply().to_string());
    let sid = start(&io, &client, &mut j, &ws, "$SESSION");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let shown = shell.open_session(&ws, &sid, SETTLE);
    let first = json!({ "percent": 2, "figures": "21.4k / 1.0M" });
    let (metered, d) = shell.wait(SETTLE, |d| *context(d) == first);
    j.guard(
        "the meter shows claude's own percent of the window claude reports",
        shown && metered,
        json!({ "context": context(&d) }),
    );

    j.step("the next turn's answer says 400k, where the turn's result still says 1M");
    goal_stub::control(&sandbox, "usage", "53900 1000000");
    goal_stub::control(&sandbox, "context", &second_reply(&cwd).to_string());
    let calls: Vec<String> = (1..=5)
        .map(|n| {
            json!({
                "type": "assistant",
                "message": { "role": "assistant", "content": [], "usage": { "input_tokens": 53_000 + n, "output_tokens": 1 } },
                "session_id": "{sid}",
            })
            .to_string()
        })
        .collect();
    goal_stub::control(&sandbox, "script", &calls.join("\n"));
    goal_stub::control(&sandbox, "hold-context", "");
    let before = asks(&sandbox, &sid);
    say(&mut shell, "E2E_SECOND");
    let (ended, d) = shell.wait(SETTLE, |d| at_rest(d, 2) && asks(&sandbox, &sid) > before);
    std::thread::sleep(QUIET);
    let in_flight = asks(&sandbox, &sid) - before;
    j.guard(
        "six calls cost one request while it goes unanswered, and the turn ends without it",
        ended && in_flight == 1 && *context(&d) == first,
        json!({ "context": context(&d), "asked": in_flight }),
    );
    goal_stub::clear(&sandbox, "script");
    goal_stub::clear(&sandbox, "hold-context");
    goal_stub::control(&sandbox, "release", "");
    let second = json!({ "percent": 13, "figures": "53.9k / 400.0k" });
    let (metered, d) = shell.wait(SETTLE, |d| *context(d) == second);
    std::thread::sleep(QUIET);
    let asked = asks(&sandbox, &sid) - before;
    j.guard(
        "the answer moves the meter to 13% of 400k, and one more request covers the calls it missed",
        metered && asked == 2,
        json!({ "context": context(&d), "asked": asked }),
    );
    j.guard(
        "no breakdown is read while the pop-up is shut",
        breakdown(&d).is_null(),
        json!({ "breakdown": breakdown(&d) }),
    );

    j.step("the meter opens the breakdown");
    shell.click("status:ctx");
    let (opened, d) = shell.wait(SETTLE, |d| painted(d, POPOVER) && rows(d).len() > 5);
    j.guard(
        "every row claude counts shows under its own name, the header agrees with the meter, and only rows whose items add up can open",
        opened
            && breakdown(&d)["percent"] == 13
            && breakdown(&d)["figures"] == "53.9k / 400.0k"
            && row(&d, "Skills").is_some_and(|r| r["open"].is_null())
            && row(&d, "Messages").is_some_and(|r| r["open"].is_null())
            && row(&d, "Memory files").is_some_and(|r| r["open"] == false)
            && row(&d, "Borrowed notes").is_some()
            && row(&d, "Tomorrow's kind").is_none(),
        json!({ "header": { "percent": breakdown(&d)["percent"], "figures": breakdown(&d)["figures"] }, "rows": rows(&d) }),
    );

    shell.click("status:ctx:row:Memory files");
    shell.click("status:ctx:row:MCP tools");
    shell.wait(SETTLE, |d| painted(d, "status:ctx:row:MCP tools/calendar"));
    shell.click("status:ctx:row:MCP tools/calendar");
    let (nested, d) = shell.wait(SETTLE, |d| {
        painted(d, "status:ctx:row:MCP tools/calendar/list_events")
    });
    j.guard(
        "a row opens onto its items, and a server onto its tools",
        nested && painted(&d, "status:ctx:row:Memory files/CLAUDE.md"),
        json!({ "rows": rows(&d) }),
    );

    shell.click("status:ctx:row:Skills");
    shell.click("status:ctx:row:MCP tools");
    let d = shell.dump();
    j.guard(
        "a click shuts an open row, and does nothing to a row whose items don't add up",
        row(&d, "calendar").is_none() && row(&d, "tidy-changelog").is_none(),
        json!({ "rows": rows(&d) }),
    );
    shell.click("status:ctx");
    let (shut, d) = shell.wait(SETTLE, |d| !painted(d, POPOVER));
    j.guard(
        "shutting the pop-up drops its breakdown",
        shut && breakdown(&d).is_null(),
        json!({ "breakdown": breakdown(&d) }),
    );

    j.step("the board reads the same answer");
    let tips = board_tip(&mut shell, &project, &sid);
    j.guard(
        "the table's context cell says 13% too",
        tips == ["13% of the context window used"],
        json!({ "tips": tips }),
    );

    j.step("a turn left running shows on the dashboard, and is interrupted while claude owes an answer");
    show(&mut shell, &project, &ws, &sid);
    goal_stub::control(&sandbox, "slow", "");
    say(&mut shell, "E2E_SLOW");
    let (working, _) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == true && d["session"]["state"] == "running"
    });
    shell.nav(|nav, _, cx| nav.go(Route::Home, cx));
    let card = |d: &Value| {
        let home = &d["shell"]["dashboard"]["home"];
        find_key(home, "meter").filter(|m| !m.is_null())
    };
    let (carded, d) = shell.wait(SETTLE, |d| card(d).is_some());
    let meter = card(&d);
    show(&mut shell, &project, &ws, &sid);
    shell.click("status:ctx");
    let (opened, d) = shell.wait(SETTLE, |d| painted(d, POPOVER) && rows(d).len() > 5);
    let mid_turn = rows(&d).len();
    shell.key("escape");
    goal_stub::clear(&sandbox, "slow");
    let interrupted = rt.block_on(client.interrupt_session(sid.clone())).is_ok();
    let (ended, d) = shell.wait(SETTLE, |d| {
        d["session"]["streaming"] == false && *context(d) == second
    });
    j.guard(
        "the card's bar, the meter and the pop-up agree mid-turn, and the interrupt still ends the turn",
        working && carded && meter == Some(json!(13)) && opened && mid_turn == 10 && interrupted && ended,
        json!({ "card": meter, "rows": mid_turn, "ended": ended, "context": context(&d) }),
    );

    j.step("the server restarts and the desktop with it");
    let mut restarted = None;
    shell = shell.reopen_after(&io, &sandbox, |_| {
        let killed = io.handle().block_on(server.kill());
        goal_stub::control(&sandbox, "version", "2.1.256 (Claude Code)\n");
        restarted = Some((killed, io.handle().block_on(Server::start(&sandbox))));
    });
    let (killed, next) = restarted.expect("the server restarted");
    server = next;
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    show(&mut shell, &project, &ws, &sid);
    let (kept, d) = shell.wait(SETTLE, |d| *context(d) == second);
    shell.click("status:ctx");
    let (opened, open) = shell.wait(SETTLE, |d| painted(d, POPOVER) && rows(d).len() > 5);
    j.guard(
        "a chat with no process keeps its last answer, breakdown and all",
        killed && kept && opened,
        json!({ "context": context(&d), "rows": rows(&open).len() }),
    );
    shell.key("escape");

    j.step("a chat on a claude too old to be asked");
    let client = server.client();
    let old_ws = {
        let view = rt.block_on(create_workstream(&mut j, &client, &project, "Older claude"));
        text(&view, "/item/id")
    };
    j.alias(&old_ws, "$OLD_WS");
    let old = start(&io, &client, &mut j, &old_ws, "$OLD_SESSION");
    let plain = json!({ "percent": null, "figures": "53.9k" });
    show(&mut shell, &project, &old_ws, &old);
    let (tokens_only, d) = shell.wait(SETTLE, |d| *context(d) == plain);
    shell.click("status:ctx");
    shell.next_frames(1);
    let opened = painted(&shell.dump(), POPOVER);
    let tips = board_tip(&mut shell, &project, &old);
    j.guard(
        "its meter and the board show tokens only, a click opens nothing, and claude was never asked",
        tokens_only
            && !opened
            && tips == ["Context 53,900 tokens"]
            && asks(&sandbox, &old) == 0,
        json!({ "context": context(&d), "opened": opened, "tips": tips, "asked": asks(&sandbox, &old) }),
    );

    j.step("a server too old to measure");
    shell.link().hide_features(&["session_context"]);
    shell.link().hide_key("percent");
    shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    show(&mut shell, &project, &ws, &sid);
    let (tokens_only, d) = shell.wait(SETTLE, |d| *context(d) == plain);
    shell.click("status:ctx");
    shell.next_frames(1);
    let opened = painted(&shell.dump(), POPOVER);
    j.guard(
        "the measured chat falls back to tokens only, never a percent of the model's window",
        tokens_only && !opened,
        json!({ "context": context(&d), "opened": opened }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

fn find_key(value: &Value, key: &str) -> Option<Value> {
    match value {
        Value::Object(map) => map
            .get(key)
            .filter(|found| !found.is_null())
            .cloned()
            .or_else(|| map.values().find_map(|v| find_key(v, key))),
        Value::Array(items) => items.iter().find_map(|v| find_key(v, key)),
        _ => None,
    }
}
