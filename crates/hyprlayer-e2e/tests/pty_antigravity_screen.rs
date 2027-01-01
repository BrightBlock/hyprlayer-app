use std::path::Path;
use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, env_var, install, launch_log, set_engine, set_level, tool_failed,
    tool_text, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);

const PTY_AGY_SUBAGENT: &str = r#"#!/bin/sh
case "$1" in --version) printf '%s\n' "${PTY_AGY_VERSION:-1.6.7}"; exit 0 ;; esac
dir="$(dirname "$0")/../agent-control/${HYPRLAYER_TERMINAL_ID:-agy}"
mkdir -p "$dir"
stty -icanon -echo -icrnl min 0 time 1 2>/dev/null || true
rule="────────────────────────────────────────────────────────────────────────────────"
model="auto · Model Neon · high · 1 subagent · /agents"
subagent="  ● Agent(research: Codebase Helper) · Model Flash...  Checking files. · 8s"
subagent_pulse="  ○ Agent(research: Codebase Helper) · Model Flash...  Checking files. · 12s"
bg_task="  ● [12:12:43] cargo test running"
esc=$(printf '\033')
cr=$(printf '\r')
lf=$(printf '\nx'); lf=${lf%x}
paste_end="${esc}[201~"

hook() {
  [ -n "$HYPRLAYER_CTL" ] || return 0
  printf '%s\n' "$2" | "$HYPRLAYER_CTL" hook antigravity "$1" >/dev/null 2>&1 || true
}

paint_idle() {
  printf '\033[2J\033[H%s\n> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\n%s\n%s\n%s\n? for shortcuts                           %s\n' \
    "$rule" "$rule" "$subagent" "$rule" "$model"
}

paint_busy() {
  printf '\033[2J\033[H%s\n> Auto mode: edits & safe commands auto-approved (shift+tab to cycle)\n%s\n%s\n%s\n%s\nesc to cancel                             %s\n' \
    "$rule" "$rule" "$subagent_pulse" "$bg_task" "$rule" "$model"
}

paint_draft() {
  printf '\033[2J\033[H%s\n> my unfinished draft\n%s\n%s\n%s\n                                          %s\n' \
    "$rule" "$rule" "$subagent" "$rule" "$model"
}

paint_draft_blank() {
  printf '\033[2J\033[H%s\n> my unfinished draft\n%s\n%s\n%s\n' \
    "$rule" "$rule" "$subagent" "$rule"
}

paint_pasted() {
  printf '\033[2J\033[H%s\n> pasted message\n%s\n%s\n%s\n' \
    "$rule" "$rule" "$subagent" "$rule"
}

paint_ask() {
  a="  "; b="  "
  if [ "$hl" = "1" ]; then a="> "; else b="> "; fi
  printf '\033[2J\033[H────────────────────────────\n> Run rm probe.txt\n● Ran (rm probe.txt)\n%s\nRequesting permission for:\n   rm probe.txt\nRun this command?\n%s1. Yes, run command\n%s2. No, cancel\n  ↑/↓ Navigate · tab Amend\n%s\n%s\n%s\nesc to cancel                             %s\n' \
    "$rule" "$a" "$b" "$rule" "$subagent" "$rule" "$model"
}

paint_picker() {
  printf '\033[2J\033[H%s\nSelect model\n> 1. Model Neon\n  2. Model Carbon\n  ↑/↓ Navigate · enter Select · esc Cancel\n%s\n%s\n%s\nesc to cancel                             %s\n' \
    "$rule" "$rule" "$subagent" "$rule" "$model"
}

paint_interrupted() {
  printf '\033[2J\033[H> Write a long story\n  ⎿  Interrupted · What should Antigravity CLI do instead?\n%s\n>\n%s\n%s\n%s\n? for shortcuts                           %s\n' \
    "$rule" "$rule" "$subagent" "$rule" "$model"
}

mode="idle"
hl="1"
buf=""
paint_idle
printf '%s\n' "$mode" > "$dir/state"

while :; do
  if [ -f "$dir/cmd" ]; then
    cmd=$(cat "$dir/cmd" 2>/dev/null)
    rm -f "$dir/cmd"
    case "$cmd" in
      idle)
        mode="idle"
        paint_idle
        hook Stop '{"conversationId":"agy-subagent-1"}' ;;
      busy)
        mode="busy"
        paint_busy
        hook PreInvocation '{"conversationId":"agy-subagent-1","invocationNum":0}' ;;
      draft)
        mode="draft"
        paint_draft ;;
      draft_blank)
        mode="draft_blank"
        paint_draft_blank ;;
      ask)
        mode="ask"
        hl="1"
        paint_ask ;;
      picker)
        mode="picker"
        paint_picker ;;
      interrupted)
        mode="interrupted"
        paint_interrupted ;;
      quit)
        exit 0 ;;
    esac
    printf '%s\n' "$mode" > "$dir/state"
  fi
  chunk=$(dd bs=4096 count=1 2>/dev/null; printf x); chunk=${chunk%x}
  [ -n "$chunk" ] || continue
  if [ "$mode" = "ask" ]; then
    case "$chunk" in
      *"${esc}[B"*) hl="2"; paint_ask ;;
      *"${esc}[A"*) hl="1"; paint_ask ;;
    esac
    case "$chunk" in
      *"$cr"*|*"$lf"*)
        printf 'picked %s\n' "$hl" >> "$dir/prompts.log"
        mode="busy"
        paint_busy
        printf '%s\n' "$mode" > "$dir/state" ;;
    esac
  else
    buf="${buf}${chunk}"
    case "$buf" in
      *"$cr"*)
        printf '%s\n' "$buf" >> "$dir/messages.log"
        buf=""
        paint_idle ;;
      *"$paste_end"*)
        paint_pasted ;;
    esac
  fi
done
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pty_antigravity_screen() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let agy = install(&sandbox, "agy", PTY_AGY_SUBAGENT);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("pty_antigravity_screen", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "AgySubagent").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "antigravity", &agy, &[]).await;
    update_settings(&mut j, &c, |s| {
        s.multiplexer.enabled = true;
        s.agent_control.max_live_children = 10;
    })
    .await;
    let lead = start_lead(&mut j, &c, &ws).await;
    let mut mcp = driver(&mut j, &sandbox, &lead).await;

    j.step("idle Antigravity showing a running-subagent panel reads idle and takes a message");
    let spawned = mcp
        .call("spawn_agent", json!({ "terminal_engine": "antigravity" }))
        .await;
    assert!(
        !tool_failed(&spawned),
        "spawn_agent: {}",
        tool_text(&spawned)
    );
    let term = text(&parsed(&spawned), "/terminalId");
    j.alias(&term, "$AGY");
    let log = launch_log(&sandbox, &term);
    let messages = log.join("messages.log");
    let prompts = log.join("prompts.log");
    let idle = eventually_state(&mut mcp, &term, "idle").await;
    let sent = mcp
        .call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_IDLE_SUBAGENT" }),
        )
        .await;
    let delivery = parsed(&sent).as_str().unwrap_or_default().to_string();
    let arrived = eventually(IO, || file_contains(&messages, "E2E_IDLE_SUBAGENT")).await;
    j.guard(
        "screen watcher sees idle under the subagent panel and message_agent delivers immediately",
        idle && !tool_failed(&sent) && delivery == "sent" && arrived,
        json!({ "idle": idle, "delivery": delivery, "arrived": arrived }),
    );

    j.step("working Antigravity showing a pulsing subagent row queues a message until idle");
    command(&log, "busy").await;
    let working = eventually_state(&mut mcp, &term, "working").await
        && eventually_screen(&mut mcp, &term, |s| {
            s.contains("esc to cancel") && s.contains("○ Agent(")
        })
        .await;
    let queued = mcp
        .call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_BUSY_SUBAGENT" }),
        )
        .await;
    let queued_delivery = parsed(&queued).as_str().unwrap_or_default().to_string();
    let held_while_busy = !file_contains(&messages, "E2E_BUSY_SUBAGENT");
    command(&log, "idle").await;
    let arrived_after_idle = eventually(IO, || file_contains(&messages, "E2E_BUSY_SUBAGENT")).await;
    j.guard(
        "message_agent queues while working with the subagent panel and delivers once idle",
        working
            && !tool_failed(&queued)
            && queued_delivery.starts_with("queued")
            && held_while_busy
            && arrived_after_idle,
        json!({
            "working": working,
            "queued": queued_delivery.starts_with("queued"),
            "heldWhileBusy": held_while_busy,
            "arrivedAfterIdle": arrived_after_idle,
        }),
    );

    j.step("a person's draft is still refused while the subagent panel is showing");
    command(&log, "draft").await;
    let _ = eventually_screen(&mut mcp, &term, |s| {
        s.contains("> my unfinished draft") && s.contains("auto · Model Neon")
    })
    .await;
    let refused_status = refusal(
        &mcp.call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_DRAFT_STATUS" }),
        )
        .await,
    );
    command(&log, "draft_blank").await;
    let _ = eventually_screen(&mut mcp, &term, |s| {
        s.contains("> my unfinished draft") && !s.contains("auto · Model Neon")
    })
    .await;
    let refused_blank = refusal(
        &mcp.call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_DRAFT_BLANK" }),
        )
        .await,
    );
    let untouched = !file_contains(&messages, "E2E_DRAFT_STATUS")
        && !file_contains(&messages, "E2E_DRAFT_BLANK");
    j.guard(
        "drafts with a right-aligned footer or blank footer both refuse messages with a draft error",
        refused_status.contains("draft") && refused_blank.contains("draft") && untouched,
        json!({
            "refusedStatus": refused_status.contains("draft"),
            "refusedBlank": refused_blank.contains("draft"),
            "untouched": untouched,
        }),
    );

    j.step("permission prompt over a subagent panel blocks messages, answers cleanly, and interrupt settles idle");
    command(&log, "ask").await;
    let asking = eventually_state(&mut mcp, &term, "awaiting_permission").await;
    let refused_ask = refusal(
        &mcp.call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_DURING_ASK" }),
        )
        .await,
    );
    let prompt_res = mcp
        .call("read_prompt", json!({ "terminal_id": term }))
        .await;
    let prompt = parsed(&prompt_res);
    let prompt_ok = !tool_failed(&prompt_res)
        && prompt["kind"] == json!("permission")
        && prompt["tool"] == json!("Bash")
        && prompt["options"]
            .as_array()
            .is_some_and(|opts| opts.len() == 2);
    let answered = mcp
        .call(
            "answer_prompt",
            json!({
                "terminal_id": term,
                "prompt_id": prompt["promptId"],
                "option": 2,
            }),
        )
        .await;
    let picked = eventually(IO, || file_contains(&prompts, "picked 2")).await;
    let resumed_working = eventually_state(&mut mcp, &term, "working").await;
    command(&log, "interrupted").await;
    let interrupted_idle = eventually_state(&mut mcp, &term, "idle").await;
    j.guard(
        "permission prompt parses and answers with the subagent panel below it, then Interrupted settles idle",
        asking
            && refused_ask.contains("asking")
            && prompt_ok
            && !tool_failed(&answered)
            && picked
            && resumed_working
            && interrupted_idle,
        json!({
            "asking": asking,
            "promptOk": prompt_ok,
            "picked": picked,
            "resumedWorking": resumed_working,
            "interruptedIdle": interrupted_idle,
        }),
    );

    j.step("model picker over a subagent panel refuses messages and fails safe on read_prompt");
    command(&log, "picker").await;
    let _ = eventually_screen(&mut mcp, &term, |s| s.contains("Select model")).await;
    let refused_picker = refusal(
        &mcp.call(
            "message_agent",
            json!({ "terminal_id": term, "text": "E2E_DURING_PICKER" }),
        )
        .await,
    );
    let picker_prompt = parsed(
        &mcp.call("read_prompt", json!({ "terminal_id": term }))
            .await,
    );
    let picker_unknown = picker_prompt["kind"] == json!("unknown")
        && picker_prompt["options"]
            .as_array()
            .is_some_and(Vec::is_empty);
    let picker_untouched = !file_contains(&messages, "E2E_DURING_PICKER");
    j.guard(
        "open model picker refuses messages as a prompt and exposes no answerable options",
        refused_picker.contains("showing a prompt") && picker_unknown && picker_untouched,
        json!({
            "refusedPicker": refused_picker.contains("showing a prompt"),
            "pickerUnknown": picker_unknown,
            "pickerUntouched": picker_untouched,
        }),
    );

    command(&log, "quit").await;
    j.finish();
}

async fn command(log: &Path, name: &str) {
    let state = log.join("state");
    let _ = std::fs::remove_file(&state);
    std::fs::write(log.join("cmd"), name).expect("write stand-in command");
    assert!(
        eventually(IO, || {
            std::fs::read_to_string(&state)
                .map(|s| s.trim() == name)
                .unwrap_or(false)
                || name == "quit"
        })
        .await,
        "stand-in never entered {name}"
    );
}

fn file_contains(path: &Path, needle: &str) -> bool {
    std::fs::read_to_string(path)
        .map(|s| s.contains(needle))
        .unwrap_or(false)
}

async fn start_lead(j: &mut Journey, c: &RpcClient, ws: &str) -> String {
    let (session, _prompt, _stream_id, _events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_START".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: Some(PermissionMode::BypassPermissions),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$LEAD");
    j.call(
        c,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let done = c
            .get_session_log(session.id.clone())
            .await
            .expect("get_session_log")
            .iter()
            .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }));
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    session.id
}

async fn driver(j: &mut Journey, sandbox: &Sandbox, session_id: &str) -> McpDriver {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let env = agent_env(sandbox, session_id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

async fn pty_state(mcp: &mut McpDriver, terminal_id: &str) -> String {
    let agents = parsed(&mcp.call("list_agents", json!({})).await);
    agents["ptyAgents"]
        .as_array()
        .and_then(|all| all.iter().find(|a| a["terminalId"] == json!(terminal_id)))
        .and_then(|a| a["state"].as_str())
        .unwrap_or_default()
        .to_string()
}

async fn eventually_state(mcp: &mut McpDriver, terminal_id: &str, want: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if pty_state(mcp, terminal_id).await == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn eventually_screen(
    mcp: &mut McpDriver,
    terminal_id: &str,
    check: impl Fn(&str) -> bool,
) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let res = mcp
            .call(
                "read_terminal",
                json!({ "terminal_id": terminal_id, "lines": 30 }),
            )
            .await;
        let screen = parsed(&res).as_str().unwrap_or_default().to_string();
        if check(&screen) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

fn refusal(result: &Value) -> String {
    if !tool_failed(result) {
        return "ok".into();
    }
    tool_text(result)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}
