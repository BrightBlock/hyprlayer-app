//! The subagent drawer on a session's composer in the GPUI client: hidden with no subagents, one
//! strip while minimized, a row each when expanded (remembered across a relaunch), an amber row
//! whose Answer finds the ask, and the transcript leaving those subagents to the drawer until one
//! finishes and leaves one collapsed line behind. For claude's background agents, an agent spawned
//! through hyprlayer, and an OpenCode subagent, against stubs. Needs `--features gpui`.
#![cfg(unix)] // windows: its stub agents are `#!/bin/sh` scripts

use std::time::Duration;

use gpui::Focusable as _;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::{agent_env, env_var, set_level, tool_text, McpDriver};
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{eventually, json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const LEAD_START: Duration = Duration::from_secs(60);

/// `FAN_OUT` backgrounds three agents, the third asking permission, and closes them once
/// `<sandbox>/gate` exists. `SPAWN_CHILD` reports the `spawn_agent` call whose child the scenario
/// made; that child's own turn (`E2E_CHILD`) runs until `<sandbox>/child-gate` exists. `SPAWN_CRASH`
/// and `E2E_CRASH` are the same for a child whose harness dies once `<sandbox>/crash-gate` exists.
/// `LEAD_FAN` backgrounds one agent that runs until `<sandbox>/lead-gate` exists.
const CLAUDE: &str = r##"#!/bin/sh
if [ "$1" = --version ]; then echo "2.1.295 (Claude Code)"; exit 0; fi
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
root="$(dirname "$0")/.."
mkdir -p "$root/goal-control/$sid"
env > "$root/goal-control/$sid/agent-env"
say() { printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"%s"}]},"session_id":"%s"}\n' "$1" "$sid"; }
call() { printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"%s","name":"%s","input":%s}]},"parent_tool_use_id":%s,"session_id":"%s"}\n' "$1" "$2" "$3" "$4" "$sid"; }
answer() { printf '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"%s","content":"%s","is_error":false}]},"session_id":"%s"}\n' "$1" "$2" "$sid"; }
done_turn() { printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}\n' "$sid"; }
wait_for() { while [ ! -e "$root/$1" ]; do sleep 0.1; done; }
started=""
while IFS= read -r line; do
  case "$line" in
    *control_response*) continue ;;
  esac
  [ -z "$started" ] && printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
  started=1
  case "$line" in
    *FAN_OUT*)
      n=0
      for title in "Reproduce goal-card flake" "Review hook path" "Check archive model"; do
        n=$((n + 1))
        call "toolu_agent$n" Agent "{\"description\":\"$title\",\"prompt\":\"go\",\"run_in_background\":true}" null
        answer "toolu_agent$n" "Async agent launched"
      done
      call toolu_c1 Bash '{"command":"cargo nextest run goal_card"}' '"toolu_agent1"'
      call toolu_c2 Read '{"file_path":"/w/hooks/path.rs"}' '"toolu_agent2"'
      call toolu_c3 Bash '{"command":"tlc.sh verify-archive"}' '"toolu_agent3"'
      say E2E_FANNED
      done_turn
      printf '{"type":"control_request","request_id":"perm-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"tlc.sh verify-archive"},"tool_use_id":"toolu_c3"}}\n'
      IFS= read -r _ || break
      wait_for gate
      for n in 1 2 3; do
        answer "toolu_c$n" "ok"
        printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"E2E_FOUND_%s"}]},"parent_tool_use_id":"toolu_agent%s","session_id":"%s"}\n' "$n" "$n" "$sid"
        printf '{"type":"system","subtype":"task_notification","task_id":"task%s","tool_use_id":"toolu_agent%s","status":"completed","session_id":"%s"}\n' "$n" "$n" "$sid"
      done
      say E2E_GATHERED
      done_turn
      ;;
    *SPAWN_CHILD*)
      wait_for child-id
      call toolu_spawn mcp__hyprlayer__spawn_agent '{"title":"Child review","prompt":"E2E_CHILD"}' null
      answer toolu_spawn "{\\\"sessionId\\\":\\\"$(cat "$root/child-id")\\\"}"
      say E2E_SPAWNED
      done_turn
      ;;
    *SPAWN_CRASH*)
      wait_for crash-id
      call toolu_crashing mcp__hyprlayer__spawn_agent '{"title":"Crash review of every archive, restore and install path on both platforms and the test hosts","prompt":"E2E_CRASH"}' null
      answer toolu_crashing "{\\\"sessionId\\\":\\\"$(cat "$root/crash-id")\\\"}"
      say E2E_CRASH_SPAWNED
      done_turn
      ;;
    *E2E_CRASH*)
      call toolu_doomed Bash '{"command":"cargo check"}' null
      wait_for crash-gate
      exit 3
      ;;
    *LEAD_FAN*)
      call toolu_lead Agent '{"description":"Lead probe","prompt":"go","run_in_background":true}' null
      answer toolu_lead "Async agent launched"
      say E2E_LEAD_FANNED
      done_turn
      wait_for lead-gate
      printf '{"type":"system","subtype":"task_notification","task_id":"lead1","tool_use_id":"toolu_lead","status":"completed","session_id":"%s"}\n' "$sid"
      done_turn
      ;;
    *E2E_CHILD*)
      call toolu_child Bash '{"command":"cargo check"}' null
      wait_for child-gate
      answer toolu_child "ok"
      say E2E_CHILD_DONE
      done_turn
      ;;
    *)
      say E2E_PLAIN
      done_turn
      ;;
  esac
done
"##;

fn start(
    io: &Io,
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    harness: Harness,
    model: Option<&str>,
    input: &str,
) -> String {
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            input.into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(harness),
                model: model.map(str::to_string),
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

fn drawer(dump: &Value) -> &Value {
    &dump["session"]["composer"]["drawer"]
}

fn rows(dump: &Value) -> impl Iterator<Item = &Value> {
    dump["session"]["rows"].as_array().into_iter().flatten()
}

fn said(dump: &Value, text: &str) -> bool {
    rows(dump).any(|r| r["text"].as_str().is_some_and(|t| t.contains(text)))
}

/// The transcript rows that are a subagent's block or the line one left.
fn blocks(dump: &Value) -> Vec<(String, String)> {
    rows(dump)
        .filter(|r| {
            let text = r["text"].as_str().unwrap_or_default();
            matches!(r["kind"].as_str(), Some("agent" | "subagent"))
                || text.contains("spawn_agent")
                || text.starts_with("Task")
        })
        .map(|r| {
            let kind = r["kind"].as_str().unwrap_or_default().to_string();
            (kind, untimed(r["text"].as_str().unwrap_or_default()))
        })
        .collect()
}

/// A line without how long it took, which differs run to run; the time's shape is kept.
fn untimed(line: &str) -> String {
    match line.rsplit_once(" in ") {
        Some((head, time)) if time.chars().all(|c| c.is_ascii_digit() || c == ':') => {
            format!("{head} in m:ss")
        }
        _ => line.to_string(),
    }
}

fn agent_row(dump: &Value, title: &str) -> Option<String> {
    rows(dump)
        .find(|r| r["kind"] == "agent" && r["text"].as_str().is_some_and(|t| t.contains(title)))
        .and_then(|r| r["id"].as_str().map(str::to_string))
}

/// The drawer without the order its rows' steps happened to move in.
fn shown(dump: &Value) -> Value {
    let drawer = drawer(dump);
    json!({
        "expanded": drawer["expanded"],
        "agents": drawer["agents"],
        "needsYou": drawer["needsYou"],
        "rows": drawer["rows"],
    })
}

fn send(shell: &mut Shell, text: &str) {
    shell.wait(SETTLE, |d| painted(d, "composer:box"));
    shell.click("composer:box");
    shell.type_text(text);
    shell.key("enter");
}

/// A child of `sid` made through its own `spawn_agent`.
fn spawn_child(io: &Io, sandbox: &Sandbox, sid: &str, prompt: &str, title: &str) -> String {
    io.handle().block_on(async {
        let token = || !env_var(&agent_env(sandbox, sid), "HYPRLAYER_AGENT_TOKEN").is_empty();
        eventually(SETTLE, token).await;
        let mut mcp = McpDriver::start(&agent_env(sandbox, sid), false);
        mcp.initialize("2025-06-18").await;
        let args = json!({ "prompt": prompt, "title": title });
        let spawned = mcp.call("spawn_agent", args).await;
        let spawned: Value = serde_json::from_str(&tool_text(&spawned)).unwrap_or_default();
        text(&spawned, "/sessionId")
    })
}

/// Hands the stub the id its next `spawn_agent` call reports.
fn name_child(sandbox: &Sandbox, name: &str, id: &str) {
    let part = sandbox.root.join(format!("{name}.part"));
    std::fs::write(&part, id)
        .and_then(|()| std::fs::rename(&part, sandbox.root.join(name)))
        .expect("name the child");
}

#[test]
fn gpui_subagents() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", CLAUDE);
    let stub = env!("CARGO_BIN_EXE_opencode_stub");
    sandbox.stage_tool("opencode", &format!("#!/bin/sh\nexec '{stub}' \"$@\"\n"));
    let mut j = Journey::new("gpui_subagents", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Subagents"));
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS");
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let sid = start(
        &io,
        &mut j,
        &client,
        &ws,
        Harness::Claude,
        None,
        "E2E_FIRST",
    );
    j.alias(&sid, "$SESSION");

    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);

    j.step("a session with no subagents has no drawer");
    let opened = shell.open_session(&ws, &sid, SETTLE);
    let (settled, d) = shell.wait(SETTLE, |d| {
        said(d, "E2E_PLAIN") && painted(d, "composer:box")
    });
    j.guard(
        "the composer paints without one",
        opened && settled && drawer(&d).is_null() && !painted(&d, "drawer:strip"),
        json!({ "drawer": drawer(&d) }),
    );

    j.step("three background agents sit in one strip, and none of their blocks in the transcript");
    send(&mut shell, "FAN_OUT");
    let (stripped, d) = shell.wait(SETTLE, |d| {
        painted(d, "drawer:strip")
            && drawer(d)["agents"] == "3 agents"
            && drawer(d)["needsYou"] == "1 needs you"
            && said(d, "E2E_FANNED")
    });
    j.guard(
        "the strip counts them and who needs the user, minimized by default",
        stripped && drawer(&d)["expanded"] == false,
        shown(&d),
    );
    j.guard(
        "the transcript draws none of the three while they run",
        blocks(&d).is_empty(),
        json!(blocks(&d)),
    );

    j.step("the strip expands into a row each, and a row opens on its calls");
    let expanded = shell.click("drawer:strip")
        && shell
            .wait(SETTLE, |d| {
                painted(d, "drawer:row:2") && painted(d, "drawer:answer:2")
            })
            .0;
    let d = shell.dump();
    j.guard(
        "each row has its title, harness and latest step, the asking one its command",
        expanded,
        shown(&d),
    );
    let opened =
        shell.click("drawer:row:0") && shell.wait(SETTLE, |d| painted(d, "drawer:detail:0")).0;
    let d = shell.dump();
    j.guard(
        "the first row shows its calls in place",
        opened && drawer(&d)["rows"][0]["open"] == true,
        shown(&d),
    );

    j.step("the drawer stays expanded across a relaunch");
    let mut shell = shell.relaunch(&io, &sandbox);
    shell.wait(SETTLE, |d| {
        painted(d, "drawer:minimize") || painted(d, &project_row)
    });
    if !painted(&shell.dump(), "drawer:minimize") {
        shell.click(&project_row);
        shell.open_session(&ws, &sid, SETTLE);
    }
    let (kept, d) = shell.wait(SETTLE, |d| {
        painted(d, "drawer:answer:2") && drawer(d)["expanded"] == true
    });
    j.guard(
        "it comes back expanded, the ask still open",
        kept,
        shown(&d),
    );

    j.step("Answer finds the permission card, and allowing it clears the amber row");
    let answered = shell.click("drawer:answer:2")
        && shell
            .wait(SETTLE, |d| painted(d, "permission:perm-1:allow"))
            .0
        && shell.click("permission:perm-1:allow");
    let (cleared, d) = shell.wait(SETTLE, |d| {
        drawer(d)["agents"] == "3 agents" && drawer(d)["needsYou"].is_null()
    });
    j.guard(
        "all three run on with nothing asked",
        answered && cleared,
        shown(&d),
    );
    let minimized =
        shell.click("drawer:minimize") && shell.wait(SETTLE, |d| painted(d, "drawer:strip")).0;
    j.guard(
        "the chevron minimizes it again",
        minimized && drawer(&shell.dump())["expanded"] == false,
        shown(&shell.dump()),
    );

    j.step("finished agents leave the drawer, each leaving one collapsed line in the transcript");
    std::fs::write(sandbox.root.join("gate"), "").expect("open the gate");
    let (gone, d) = shell.wait(SETTLE, |d| {
        drawer(d).is_null() && said(d, "E2E_GATHERED") && blocks(d).len() == 3
    });
    j.guard(
        "the drawer is gone and the three lines say how long each took",
        gone && !painted(&d, "drawer:strip"),
        json!(blocks(&d)),
    );
    let line = agent_row(&d, "Review hook path").unwrap_or_default();
    let toggle = format!("{line}#toggle");
    let unfolded = shell.wait(SETTLE, |d| painted(d, &toggle)).0
        && shell.click(&toggle)
        && shell
            .wait(SETTLE, |d| {
                rows(d).any(|r| r["id"] == line.as_str() && r["open"] == true)
            })
            .0;
    j.guard("a line expands", unfolded, json!(unfolded));

    j.step("an agent spawned through hyprlayer sits in the drawer until its turn ends");
    send(&mut shell, "SPAWN_CHILD");
    let child = spawn_child(&io, &sandbox, &sid, "E2E_CHILD", "Child review");
    j.alias(&child, "$CHILD");
    name_child(&sandbox, "child-id", &child);
    let (held, d) = shell.wait(SETTLE, |d| {
        drawer(d)["agents"] == "1 agent"
            && drawer(d)["rows"][0]["step"]
                .as_str()
                .is_some_and(|s| s.contains("cargo check"))
            && said(d, "E2E_SPAWNED")
    });
    j.guard(
        "its row reads its own transcript, and the spawn call is not in this one",
        held && blocks(&d).len() == 3,
        json!({ "drawer": shown(&d), "blocks": blocks(&d) }),
    );
    std::fs::write(sandbox.root.join("child-gate"), "").expect("end the child's turn");
    let (left, d) = shell.wait(SETTLE, |d| drawer(d).is_null() && blocks(d).len() == 4);
    j.guard(
        "its line takes the spawn call's place",
        left,
        json!(blocks(&d)),
    );

    j.step(
        "a spawned agent that crashes leaves a line saying so, its outcome clear of a long title",
    );
    send(&mut shell, "SPAWN_CRASH");
    let doomed = spawn_child(&io, &sandbox, &sid, "E2E_CRASH", "Crash review");
    j.alias(&doomed, "$CRASHING");
    name_child(&sandbox, "crash-id", &doomed);
    let (held, d) = shell.wait(SETTLE, |d| {
        drawer(d)["agents"] == "1 agent" && said(d, "E2E_CRASH_SPAWNED")
    });
    j.guard("it sits in the drawer while it runs", held, shown(&d));
    std::fs::write(sandbox.root.join("crash-gate"), "").expect("crash the child");
    let (failed, d) = shell.wait(SETTLE, |d| {
        drawer(d).is_null() && blocks(d).iter().any(|(_, line)| line.contains("failed"))
    });
    j.guard("its line says it failed", failed, json!(blocks(&d)));
    let line = agent_row(&d, "Crash review").unwrap_or_default();
    shell.wait(SETTLE, |d| painted(d, &format!("{line}#outcome")));
    let row = shell.bounds_of(&format!("{line}#toggle"));
    let outcome = shell.bounds_of(&format!("{line}#outcome"));
    let clear = row.zip(outcome).is_some_and(|(row, outcome)| {
        outcome.size.width > gpui::px(0.) && outcome.right() <= row.right()
    });
    j.guard(
        "the outcome and time stay inside the line",
        clear,
        json!(clear),
    );

    j.step("an OpenCode subagent gets the same drawer and the same line");
    let control = sandbox.app_data.join("opencode/opencode-stub");
    std::fs::create_dir_all(&control).expect("the stub's data dir");
    std::fs::write(
        control.join("control.json"),
        json!({ "subagent": true }).to_string(),
    )
    .expect("write the stub's control");
    let other = start(
        &io,
        &mut j,
        &client,
        &ws,
        Harness::Opencode,
        Some("opencode/stub-free"),
        "E2E_FAN",
    );
    j.alias(&other, "$OPENCODE");
    let opened = shell.open_session(&ws, &other, SETTLE);
    let (asked, d) = shell.wait(SETTLE, |d| {
        d["session"]["id"] == other.as_str() && drawer(d)["needsYou"] == "1 needs you"
    });
    j.guard(
        "its strip needs the user, and the transcript has no block for it",
        opened && asked && blocks(&d).is_empty(),
        json!({ "drawer": shown(&d), "blocks": blocks(&d) }),
    );
    let expanded =
        shell.click("drawer:strip") && shell.wait(SETTLE, |d| painted(d, "drawer:answer:0")).0;
    let answered = shell.click("drawer:answer:0");
    let (carded, d) = shell.wait(SETTLE, |d| {
        d["painted"].as_array().is_some_and(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .any(|id| id.starts_with("permission:") && id.ends_with(":allow"))
        })
    });
    let allow = d["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|id| id.starts_with("permission:") && id.ends_with(":allow"))
        .unwrap_or_default()
        .to_string();
    let allowed = shell.click(&allow);
    let (cleared, d) = shell.wait(SETTLE, |d| {
        drawer(d)["agents"] == "1 agent" && drawer(d)["needsYou"].is_null()
    });
    j.guard(
        "the row is answered from its card",
        expanded && answered && carded && allowed && cleared,
        shown(&d),
    );
    std::fs::write(control.join("subagent-release"), "").expect("end the subagent");
    let (finished, d) = shell.wait(SETTLE, |d| drawer(d).is_null() && blocks(d).len() == 1);
    j.guard("it leaves one line behind", finished, json!(blocks(&d)));

    j.step("the Lead's composer has no drawer, and its transcript keeps the running block");
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let (docked, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    shell.nav(|n, window, cx| {
        if let Some((_, ask)) = &n.lead_ask {
            ask.read(cx)
                .input
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        }
    });
    shell.type_text("LEAD_FAN");
    shell.key("enter");
    let probe = |d: &Value| {
        (d["shell"]["lead"]["chat"].as_array().into_iter().flatten())
            .any(|r| r["text"].as_str().is_some_and(|t| t.contains("Lead probe")))
    };
    let (running, d) = shell.wait(LEAD_START, |d| {
        d["shell"]["lead"]["dock"] == "open" && painted(d, "lead-dock-panel") && probe(d)
    });
    j.guard(
        "its background agent shows in the chat and in no drawer",
        docked && running && !painted(&d, "drawer") && !painted(&d, "drawer:strip"),
        json!({ "dock": d["shell"]["lead"]["dock"], "drawer": painted(&d, "drawer") }),
    );
    std::fs::write(sandbox.root.join("lead-gate"), "").expect("end the Lead's agent");

    shell.quit();
    io.handle().block_on(server.shutdown(&client));
    j.finish();
}
