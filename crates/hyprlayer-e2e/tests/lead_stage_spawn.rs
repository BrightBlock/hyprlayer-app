//! A project's Lead spawns every stage with that stage's own tool lists (ADR-0007), though its
//! own General session pre-approves none of them; its children never run above its mode.
//!
//! The Lead and its children are `goal_stub`'s claude stand-in, the Lead driven through
//! `hyprlayer-server mcp`.
#![cfg(unix)] // windows: not yet ported: its PTY stub agents are `#!/bin/sh` scripts

use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::pipeline::policy_for;
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_core::{SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    agent_env, env_var, install, launch_log, lines, set_engine, set_level, tool_failed, tool_text,
    update_settings, McpDriver, PTY_CLAUDE,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{eventually, json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const IO: Duration = Duration::from_secs(30);

/// Half cmd.exe's 8191-char cap, which claude's npm shim runs under on Windows: batch quoting
/// doubles every `"`.
const ARGV_BOUND: usize = 4096;

const PLAN: &str = "---\ntitle: Stage plan\ntype: plan\nstatus: draft\nauthor: e2e\n---\n\n\
# Stage plan\n\n## Phase 1\n\n- [ ] Raise the counter\n";

const STAGES: [Stage; 8] = [
    Stage::Research,
    Stage::Plan,
    Stage::Implement,
    Stage::Validate,
    Stage::Commit,
    Stage::Ship,
    Stage::Revise,
    Stage::General,
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_stage_spawn() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("lead_stage_spawn", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Stages").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    update_settings(&mut j, &c, |s| {
        let mut lead = s.agent_control.lead();
        lead.max_live_children = 16;
        s.agent_control.lead = Some(lead);
        s.agent_control.max_live_children = 16;
    })
    .await;

    j.step("the project's Lead starts in its default auto mode");
    let lead = j
        .call(
            &c,
            Request::MessageLead {
                project_path: project.clone(),
                text: "E2E_LEAD".into(),
            },
        )
        .await
        .expect("message_lead");
    let lead = lead.as_str().unwrap_or_default().to_string();
    j.alias(&lead, "$LEAD");
    first_turn_done(&c, &lead).await;
    let lead_env = env_of(&sandbox, &lead).await;
    j.alias(env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN"), "$LEAD_TOKEN");
    let launch = first_launch(&sandbox, &lead).await;
    let agents = std::fs::read_to_string(flag(&launch, "--agents")).unwrap_or_default();
    j.note("leadArgvChars", json!(launch.len()));
    j.guard(
        "the Lead's argv stays far under cmd.exe's cap, its prompt in the file --agents names",
        launch.len() < ARGV_BOUND && agents.contains("You are the Lead Engineer"),
        json!({ "underBound": launch.len() < ARGV_BOUND, "promptInFile": agents.contains("You are the Lead Engineer") }),
    );
    let window = flag(&launch, "--autocompact");
    j.guard(
        "the Lead pins claude's auto-compact window",
        window == "400000",
        json!({ "autocompact": window }),
    );
    let mut mcp = McpDriver::start(&lead_env, false);
    mcp.initialize("2025-06-18").await;
    let who = parsed(&mcp.call("whoami", json!({})).await);
    j.guard(
        "whoami reports a General Lead in auto",
        who["permissionMode"] == json!("auto"),
        json!({ "permissionMode": who["permissionMode"] }),
    );

    j.step("the Lead spawns every stage");
    let mut spawns = Vec::new();
    for stage in STAGES {
        let name = stage.as_str();
        let spawned = mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": format!("E2E_{}", name.to_uppercase()),
                    "title": name,
                    "stage": name,
                    "harness": "claude",
                    "workstream_id": ws,
                }),
            )
            .await;
        let id = text(&parsed(&spawned), "/sessionId");
        j.alias(&id, format!("$CHILD_{}", name.to_uppercase()));
        spawns.push((stage, refusal(&spawned), id));
    }
    let mut children = Vec::new();
    for (stage, outcome, id) in &spawns {
        let launch = first_launch(&sandbox, id).await;
        let turn = first_turn(&c, id).await;
        let policy = policy_for(*stage);
        let allowed = flag(&launch, "--allowedTools");
        let denied = flag(&launch, "--disallowedTools");
        children.push(json!({
            "stage": stage.as_str(),
            "spawn": outcome,
            "permissionMode": flag(&launch, "--permission-mode"),
            "stageAllowed": policy.allowed_tools.iter().all(|t| allowed.contains(t.as_str())),
            "stageDenied": policy.disallowed_tools.iter().all(|t| denied.contains(t.as_str())),
            "firstLine": turn.lines().next().unwrap_or_default(),
            "autocompact": flag(&launch, "--autocompact"),
        }));
    }
    j.guard(
        "each launches in the Lead's auto mode, under its stage's full allow and deny lists, opening on the stage's command",
        children.iter().zip(&spawns).all(|(child, (stage, _, _))| {
            let opens = match stage {
                Stage::Ship => "/commit",
                other => other.command().unwrap_or(""),
            };
            child["spawn"] == json!("ok")
                && child["permissionMode"] == json!("auto")
                && child["stageAllowed"] == json!(true)
                && child["stageDenied"] == json!(true)
                && child["autocompact"] == json!("")
                && text(child, "/firstLine").starts_with(opens)
        }),
        json!({ "children": children }),
    );

    j.step("the Lead approves and validates a plan");
    let plan = write_plan(&mut j, &c, &project).await;
    let mut plan_spawns = Vec::new();
    for tool in ["approve_plan", "validate_plan"] {
        let spawned = mcp
            .call(
                tool,
                json!({ "plan": plan, "harness": "claude", "workstream_id": ws }),
            )
            .await;
        let id = text(&parsed(&spawned), "/sessionId");
        j.alias(&id, format!("${}", tool.to_uppercase()));
        let launch = first_launch(&sandbox, &id).await;
        plan_spawns.push(json!({
            "tool": tool,
            "spawn": refusal(&spawned),
            "stage": parsed(&spawned)["stage"],
            "permissionMode": flag(&launch, "--permission-mode"),
        }));
    }
    j.guard(
        "approve_plan opens an implement child and validate_plan a validate child, both in auto",
        plan_spawns
            .iter()
            .all(|s| s["spawn"] == json!("ok") && s["permissionMode"] == json!("auto"))
            && plan_spawns[0]["stage"] == json!("implement")
            && plan_spawns[1]["stage"] == json!("validate"),
        json!({ "spawns": plan_spawns }),
    );

    j.step("the Lead spawns a plan agent in the user's default terminal engine");
    update_settings(&mut j, &c, |s| s.multiplexer.enabled = true).await;
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "E2E_PTY_PLAN", "stage": "plan", "workstream_id": ws }),
        )
        .await;
    update_settings(&mut j, &c, |s| s.multiplexer.enabled = false).await;
    let term = text(&parsed(&spawned), "/terminalId");
    j.alias(&term, "$PTY_PLAN");
    let launch = pty_plan_launch(&sandbox, &term, refusal(&spawned)).await;
    j.guard(
        "its claude opens on /create_plan in auto under plan's allow and deny lists",
        launched_as_plan(&launch),
        launch,
    );

    j.step("the Lead spawns a plan agent in an explicit terminal engine");
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "E2E_ENGINE_PLAN",
                "stage": "plan",
                "terminal_engine": "claude-code",
                "workstream_id": ws,
            }),
        )
        .await;
    let term = text(&parsed(&spawned), "/terminalId");
    j.alias(&term, "$ENGINE_PLAN");
    let launch = pty_plan_launch(&sandbox, &term, refusal(&spawned)).await;
    j.guard(
        "its claude-code opens on /create_plan in auto under plan's allow and deny lists",
        launched_as_plan(&launch),
        launch,
    );
    let codex = refusal(
        &mcp.call(
            "spawn_agent",
            json!({
                "prompt": "E2E_CODEX_PLAN",
                "stage": "plan",
                "terminal_engine": "codex",
                "workstream_id": ws,
            }),
        )
        .await,
    );
    j.guard(
        "a plan stage in codex is refused, not dropped",
        codex.starts_with("agent_control_denied: ") && codex.contains("plan stage"),
        json!({ "refusal": codex }),
    );

    j.step("a child still cannot run above the Lead's mode");
    let bypass = refusal(
        &mcp.call(
            "spawn_agent",
            json!({
                "prompt": "E2E_BYPASS",
                "stage": "plan",
                "harness": "claude",
                "workstream_id": ws,
                "permission_mode": "bypassPermissions",
            }),
        )
        .await,
    );
    j.guard(
        "a bypass plan child is agent_control_denied, above the Lead's own auto",
        bypass.starts_with("agent_control_denied: ")
            && bypass.contains("a child cannot run in bypass mode, above this agent's own auto"),
        json!({ "refusal": bypass }),
    );

    j.step("a Lead lowered to default still spawns plan, clamped to default");
    j.call(
        &c,
        Request::SetSessionPermissionMode {
            session_id: lead.clone(),
            mode: Some(PermissionMode::Default),
        },
    )
    .await
    .expect("set_session_permission_mode");
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "E2E_PLAN_DEFAULT", "stage": "plan", "harness": "claude", "workstream_id": ws }),
        )
        .await;
    let id = text(&parsed(&spawned), "/sessionId");
    j.alias(&id, "$CHILD_PLAN_DEFAULT");
    let launch = first_launch(&sandbox, &id).await;
    let engine_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "E2E_ENGINE_PLAN_DEFAULT",
                "stage": "plan",
                "terminal_engine": "claude-code",
                "workstream_id": ws,
            }),
        )
        .await;
    let term = text(&parsed(&engine_spawn), "/terminalId");
    j.alias(&term, "$ENGINE_PLAN_DEFAULT");
    let engine = pty_plan_launch(&sandbox, &term, refusal(&engine_spawn)).await;
    let up = refusal(
        &mcp.call(
            "spawn_agent",
            json!({
                "prompt": "E2E_ACCEPT_EDITS",
                "stage": "plan",
                "harness": "claude",
                "workstream_id": ws,
                "permission_mode": "acceptEdits",
            }),
        )
        .await,
    );
    j.guard(
        "the plan child, in a session or claude-code, launches in default, not plan's own acceptEdits, and an acceptEdits ask is refused",
        refusal(&spawned) == "ok"
            && flag(&launch, "--permission-mode") == "default"
            && engine["spawn"] == json!("ok")
            && engine["opened"] == json!(true)
            && engine["permissionMode"] == json!(["default"])
            && up.starts_with("agent_control_denied: ")
            && up.contains("above this agent's own default"),
        json!({
            "spawn": refusal(&spawned),
            "permissionMode": flag(&launch, "--permission-mode"),
            "engine": engine,
            "acceptEdits": up,
        }),
    );

    j.step("a Lead the user turned off loses the exemption");
    set_lead_enabled(&mut j, &c, false).await;
    let off = refusal(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_LEAD_OFF", "stage": "plan", "harness": "claude", "workstream_id": ws }),
        )
        .await,
    );
    set_lead_enabled(&mut j, &c, true).await;
    j.guard(
        "its plan child is refused by the stage comparison every other caller meets",
        off.starts_with("agent_control_denied: ")
            && off.contains("cannot run the plan stage, which pre-approves tools this agent's general stage does not"),
        json!({ "refusal": off }),
    );

    drop(mcp);
    server.shutdown(&c).await;
    j.finish();
}

/// A spawned PTY's launch: its first typed line, mode, and plan's tool lists in its argv.
async fn pty_plan_launch(sandbox: &Sandbox, term: &str, spawn: String) -> Value {
    let log = launch_log(sandbox, term);
    let opened = eventually(IO, || {
        lines(&log.join("stdin.log"))
            .first()
            .is_some_and(|line| line.starts_with("/create_plan "))
    })
    .await;
    let argv = lines(&log.join("argv"));
    let values = |name: &str| -> Vec<String> {
        argv.windows(2)
            .filter(|w| w[0] == name)
            .flat_map(|w| w[1].split(',').map(str::to_string).collect::<Vec<_>>())
            .collect()
    };
    json!({
        "spawn": spawn,
        "opened": opened,
        "permissionMode": values("--permission-mode"),
        "allowedTools": values("--allowedTools"),
        "disallowedTools": values("--disallowedTools"),
    })
}

fn launched_as_plan(launch: &Value) -> bool {
    launch["spawn"] == json!("ok")
        && launch["opened"] == json!(true)
        && launch["permissionMode"] == json!(["auto"])
        && lists(
            launch,
            "allowedTools",
            &policy_for(Stage::Plan).allowed_tools,
        )
        && lists(
            launch,
            "disallowedTools",
            &policy_for(Stage::Plan).disallowed_tools,
        )
}

fn lists(launch: &Value, key: &str, tools: &[String]) -> bool {
    tools.iter().all(|t| {
        launch[key]
            .as_array()
            .is_some_and(|given| given.contains(&json!(t)))
    })
}

async fn set_lead_enabled(j: &mut Journey, c: &RpcClient, enabled: bool) {
    update_settings(j, c, |s| {
        let mut lead = s.agent_control.lead();
        lead.enabled = enabled;
        s.agent_control.lead = Some(lead);
    })
    .await;
}

/// A draft plan doc in the project's thoughts; returns its path.
async fn write_plan(j: &mut Journey, c: &RpcClient, project: &str) -> String {
    let meta = j
        .call(
            c,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.to_string()),
                    scope: "shared".into(),
                    doc_type: "plan".into(),
                    title: "Stage plan".into(),
                    date: "2026-01-01".into(),
                    ticket: None,
                    tags: vec![],
                },
            },
        )
        .await
        .expect("create_doc");
    let path = j
        .call(
            c,
            Request::ResolveDocPath {
                id: text(&meta, "/id"),
            },
        )
        .await
        .expect("resolve_doc_path");
    let path = text(&path, "");
    if let Some(dir) = std::path::Path::new(&path)
        .parent()
        .and_then(std::path::Path::parent)
    {
        j.alias(dir.display().to_string(), "$SHARED");
    }
    std::fs::write(&path, PLAN).expect("write the plan");
    path
}

/// The first launch's argv from `goal_stub`'s `argv.log`, one line, space-joined.
async fn first_launch(sandbox: &Sandbox, id: &str) -> String {
    if id.is_empty() {
        return String::new();
    }
    let log = sandbox.root.join("goal-control").join(id).join("argv.log");
    eventually(IO, || log.is_file()).await;
    std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// A flag's value in a space-joined argv: everything up to the next ` --`.
fn flag(argv: &str, name: &str) -> String {
    argv.split_once(&format!("{name} "))
        .map(|(_, rest)| rest.split(" --").next().unwrap_or_default().to_string())
        .unwrap_or_default()
}

async fn first_turn(c: &RpcClient, session_id: &str) -> String {
    if session_id.is_empty() {
        return String::new();
    }
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .find_map(|e| match e.event {
            SessionEvent::UserMessage { text, .. } => Some(text),
            _ => None,
        })
        .unwrap_or_default()
}

async fn first_turn_done(c: &RpcClient, session_id: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let log = c
            .get_session_log(session_id.to_string())
            .await
            .expect("get_session_log");
        if log
            .iter()
            .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn env_of(sandbox: &Sandbox, session_id: &str) -> Vec<(String, String)> {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    agent_env(sandbox, session_id)
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

/// A refused tool's first line, `<code>: <message>`; `ok` when it was not refused.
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
