//! A project's Lead spawns every stage with that stage's own tool lists (ADR-0007), though its
//! own General session pre-approves none of them; its children never run above its mode.
//!
//! The Lead and its children are `goal_stub`'s claude stand-in, the Lead driven through
//! `hyprlayer-server mcp`.

use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::pipeline::{self, ActionPromptBodies, policy_for};
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_core::store::{LinkedPr, ObservedPr, PrState};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_CLAUDE, agent_env, env_var, install, launch_log, lines, set_engine, set_level,
    tool_failed, tool_text, update_settings,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, agy_stub, eventually, goal_stub, json, text,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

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
    run_lead_stage_spawn(Harness::Claude, "lead_stage_spawn").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_stage_spawn_antigravity() {
    run_lead_stage_spawn(Harness::Antigravity, "lead_stage_spawn_antigravity").await;
}

async fn run_lead_stage_spawn(lead_harness: Harness, scenario_name: &'static str) {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "idle-turn", "");
    if lead_harness == Harness::Antigravity {
        agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
        agy_stub::set_version(&sandbox, "1.6.7");
    }
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new(scenario_name, &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Stages").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    update_settings(&mut j, &c, |s| {
        let mut lead = s.agent_control.lead();
        lead.max_live_children = 32;
        if lead_harness == Harness::Antigravity {
            lead.harness = Some(Harness::Antigravity);
            s.tab_titles.enabled = false;
        }
        s.agent_control.lead = Some(lead);
        s.agent_control.max_live_children = 32;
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
    let lead_prompt = if lead_harness == Harness::Claude {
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
        serde_json::from_str::<Value>(&agents)
            .ok()
            .and_then(|v| {
                v["hyprlayer-lead-engineer"]["prompt"]
                    .as_str()
                    .map(str::to_string)
            })
            .unwrap_or_default()
    } else {
        let loaded = agy_stub::loads(&sandbox)
            .into_iter()
            .rev()
            .find_map(|entry| entry["appendPrompt"].as_str().map(str::to_string))
            .unwrap_or_default();
        let lead_runs_on_agy = c
            .list_leads()
            .await
            .expect("list_leads")
            .into_iter()
            .any(|v| {
                v.session_id.as_deref() == Some(lead.as_str()) && v.harness == Harness::Antigravity
            });
        j.guard(
            "the Lead runs on antigravity with its prompt delivered via session/load",
            lead_runs_on_agy && loaded.contains("You are the Lead Engineer"),
            json!({
                "runsOnAntigravity": lead_runs_on_agy,
                "promptLoaded": loaded.contains("You are the Lead Engineer"),
            }),
        );
        loaded
    };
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

    j.step("a validate prompt opening with its own slash command keeps that command, in sessions, retries and PTYs");
    let custom_prompt = "/custom:review\n\nCheck this work";
    let custom_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": custom_prompt,
                "title": "custom validate",
                "stage": "validate",
                "harness": "claude",
                "workstream_id": ws,
            }),
        )
        .await;
    let custom_id = text(&parsed(&custom_spawn), "/sessionId");
    j.alias(&custom_id, "$CUSTOM_VALIDATE");
    let custom_launch = first_launch(&sandbox, &custom_id).await;
    let custom_turn = first_turn(&c, &custom_id).await;
    let custom_policy = policy_for(Stage::Validate);
    let custom_allowed = flag(&custom_launch, "--allowedTools");
    let custom_denied = flag(&custom_launch, "--disallowedTools");
    let custom_pty_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "/custom:review\n\nCheck PTY work",
                "title": "custom validate pty",
                "stage": "validate",
                "terminal_engine": "claude-code",
                "workstream_id": ws,
            }),
        )
        .await;
    let custom_pty_id = text(&parsed(&custom_pty_spawn), "/terminalId");
    j.alias(&custom_pty_id, "$CUSTOM_VALIDATE_PTY");
    let custom_pty_log = launch_log(&sandbox, &custom_pty_id);
    let custom_pty_opened = eventually(IO, || {
        lines(&custom_pty_log.join("stdin.log"))
            .first()
            .is_some_and(|line| line.starts_with("/custom:review "))
    })
    .await;
    let custom_pty_stage = c
        .list_pty_agents(Some(ws.clone()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .find(|a| a.terminal_id == custom_pty_id)
        .and_then(|a| serde_json::to_value(a).ok())
        .and_then(|v| v["stage"].as_str().map(str::to_string));

    let all_prompts = hyprlayer_core::agent::all_stage_prompts();
    let recovered_custom = pipeline::recover_input(
        Stage::Validate,
        "/custom:review\n\nCheck this\n\nRelevant documents:\n- /doc.md",
        &all_prompts,
    );
    let recovered_plain = pipeline::recover_input(
        Stage::Validate,
        "/validate_plan Check this\n\nRelevant documents:\n- /doc.md",
        &all_prompts,
    );
    let recovered_bare = pipeline::recover_input(Stage::Validate, "/validate_plan", &all_prompts);
    let recomposed = pipeline::recompose_first_turn(
        &hyprlayer_core::agent::support(Harness::Codex).prompts,
        &all_prompts,
        &pipeline::FirstTurnPrompt {
            stage: Stage::Validate,
            input: custom_prompt,
            base_branch: "main",
            bodies: &ActionPromptBodies::default(),
            workstream_id: &ws,
        },
        "/custom:review\n\nCheck this work\n\nRelevant documents:\n- /doc.md",
    );

    let (retry_session, _, retry_stream, mut retry_events) = c
        .start_stage_session_stream(
            ws.clone(),
            Stage::Validate,
            "/custom:review\n\nRetry check".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Opencode),
                model: Some("github-copilot/gpt-5".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start failing validate session");
    j.alias(&retry_session.id, "$RETRY_VALIDATE");
    let _ = c.launch_and_converse(retry_session.id.clone()).await;
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(1), retry_events.recv()).await {
            Ok(Some(SessionEvent::Exited { .. })) | Ok(None) => break,
            _ => {}
        }
    }
    let _ = c.cancel_stream(retry_stream).await;
    drop(retry_events);
    c.set_session_harness(retry_session.id.clone(), Harness::Claude, None, None)
        .await
        .expect("switch retry harness to claude");
    let (_, _, resumed_stream, mut resumed_events) = c
        .resume_session_stream(retry_session.id.clone(), None, None, None, None)
        .await
        .expect("resume_session_stream");
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(1), resumed_events.recv()).await {
            Ok(Some(SessionEvent::TurnDone { .. })) | Ok(None) => break,
            _ => {}
        }
    }
    let _ = c.cancel_stream(resumed_stream).await;
    drop(resumed_events);
    let retried_stdin = goal_stub::stdin(&sandbox, &retry_session.id);
    let retried_text = retried_stdin
        .iter()
        .find_map(|msg| msg["message"]["content"].as_str().map(str::to_string))
        .unwrap_or_default();

    let path_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "/opt/example/plan.md please check",
                "title": "path validate",
                "stage": "validate",
                "harness": "claude",
                "workstream_id": ws,
            }),
        )
        .await;
    let path_id = text(&parsed(&path_spawn), "/sessionId");
    j.alias(&path_id, "$PATH_VALIDATE");
    let path_turn = first_turn(&c, &path_id).await;
    let root_path_composed = pipeline::compose_prompt(
        Stage::Validate,
        "/tmp is full, check the cleanup",
        "main",
        &ActionPromptBodies::default(),
        &hyprlayer_core::agent::support(Harness::Claude).prompts,
    );

    j.guard(
        "validate keeps a leading slash command in sessions, PTYs, recover_input, recompose_first_turn and retries while staying stage validate, and still prepends /validate_plan before an absolute path or root folder",
        refusal(&custom_spawn) == "ok"
            && parsed(&custom_spawn)["stage"] == json!("validate")
            && custom_turn.starts_with("/custom:review")
            && !custom_turn.contains("/validate_plan")
            && custom_policy
                .allowed_tools
                .iter()
                .all(|t| custom_allowed.contains(t.as_str()))
            && custom_policy
                .disallowed_tools
                .iter()
                .all(|t| custom_denied.contains(t.as_str()))
            && refusal(&custom_pty_spawn) == "ok"
            && custom_pty_opened
            && custom_pty_stage.as_deref() == Some("validate")
            && recovered_custom.as_deref() == Some("/custom:review\n\nCheck this")
            && recovered_plain.as_deref() == Some("Check this")
            && recovered_bare.is_none()
            && recomposed == "/custom:review\n\nCheck this work\n\nRelevant documents:\n- /doc.md"
            && retried_text == "/custom:review\n\nRetry check"
            && refusal(&path_spawn) == "ok"
            && path_turn.starts_with("/validate_plan /opt/example/plan.md please check")
            && root_path_composed == "/validate_plan /tmp is full, check the cleanup",
        json!({
            "sessionStage": parsed(&custom_spawn)["stage"],
            "sessionFirstLine": custom_turn.lines().next().unwrap_or_default(),
            "ptyOpened": custom_pty_opened,
            "ptyStage": custom_pty_stage,
            "recoveredCustom": recovered_custom,
            "recoveredPlain": recovered_plain,
            "recoveredBare": recovered_bare,
            "recomposed": recomposed,
            "retriedText": retried_text,
            "pathFirstLine": path_turn.lines().next().unwrap_or_default(),
            "rootPathComposed": root_path_composed,
        }),
    );

    j.step("instructions and spawn_agent description direct validation to stage validate");
    let tools = mcp.request("tools/list", json!({})).await;
    let spawn_tool = tools["result"]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t["name"] == "spawn_agent")
        .cloned()
        .unwrap_or(Value::Null);
    let spawn_desc = spawn_tool["description"].as_str().unwrap_or_default();
    let stage_desc = spawn_tool["inputSchema"]["properties"]["stage"]["description"]
        .as_str()
        .unwrap_or_default();
    let prompt_mentions_validate = lead_prompt.contains("stage: \"validate\"")
        && lead_prompt.contains("reviews, validates or checks finished work");
    j.guard(
        "instructions and spawn_agent name stage validate for checks, also when a named skill runs it",
        prompt_mentions_validate
            && spawn_desc.contains("validate")
            && stage_desc.contains("validate"),
        json!({
            "promptMentionsValidate": prompt_mentions_validate,
            "spawnDescMentionsValidate": spawn_desc.contains("validate"),
            "stageDescMentionsValidate": stage_desc.contains("validate"),
        }),
    );

    j.step("resuming building after validation reverts stored stage unless a PR is open or commit/ship started");
    let ws_back = text(
        &create_workstream(&mut j, &c, &project, "Resume build").await,
        "/item/id",
    );
    j.alias(&ws_back, "$WS_BACK");
    let builder_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "E2E_BUILD_1",
                "title": "builder",
                "stage": "general",
                "harness": "claude",
                "workstream_id": ws_back,
            }),
        )
        .await;
    let builder_id = text(&parsed(&builder_spawn), "/sessionId");
    j.alias(&builder_id, "$BUILDER_BACK");
    first_turn_done(&c, &builder_id).await;
    let val_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "/custom:review\n\nCheck ws_back",
                "title": "validator",
                "stage": "validate",
                "harness": "claude",
                "workstream_id": ws_back,
            }),
        )
        .await;
    let val_id = text(&parsed(&val_spawn), "/sessionId");
    j.alias(&val_id, "$VAL_BACK");
    first_turn_done(&c, &val_id).await;
    let stage_of = |views: &[Value], id: &str| {
        views
            .iter()
            .find(|v| v["item"]["id"] == id)
            .and_then(|v| v["item"]["stage"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let read_stage = async |id: &str| -> String {
        let list = c
            .list_workstreams(project.clone(), false)
            .await
            .expect("list_workstreams");
        let vals: Vec<Value> = list
            .into_iter()
            .filter_map(|v| serde_json::to_value(v).ok())
            .collect();
        stage_of(&vals, id)
    };
    let after_validate = read_stage(&ws_back).await;
    let (user_gen, _, user_gen_stream, user_gen_events) = c
        .start_stage_session_stream(
            ws_back.clone(),
            Stage::General,
            "Ask about the reviewed diff".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start user general session");
    j.alias(&user_gen.id, "$USER_GEN_BACK");
    c.launch_and_converse(user_gen.id.clone())
        .await
        .expect("launch user general session");
    let _ = c.cancel_stream(user_gen_stream).await;
    drop(user_gen_events);
    first_turn_done(&c, &user_gen.id).await;
    let after_user_general_start = read_stage(&ws_back).await;
    c.send_user_message(
        user_gen.id.clone(),
        "Follow-up question on the review".into(),
        vec![],
        None,
        None,
        None,
    )
    .await
    .expect("message user general session");
    let after_user_general_message = read_stage(&ws_back).await;

    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": builder_id, "text": "Fix the validation finding" }),
        )
        .await;
    let after_resume_build = read_stage(&ws_back).await;

    let val2_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "/custom:review\n\nRecheck ws_back",
                "title": "validator 2",
                "stage": "validate",
                "harness": "claude",
                "workstream_id": ws_back,
            }),
        )
        .await;
    let val2_id = text(&parsed(&val2_spawn), "/sessionId");
    j.alias(&val2_id, "$VAL2_BACK");
    first_turn_done(&c, &val2_id).await;
    let (user_impl, _, user_impl_stream, user_impl_events) = c
        .start_stage_session_stream(
            ws_back.clone(),
            Stage::Implement,
            "Person resumes implement".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start user implement session");
    j.alias(&user_impl.id, "$USER_IMPL_BACK");
    c.launch_and_converse(user_impl.id.clone())
        .await
        .expect("launch user implement session");
    let _ = c.cancel_stream(user_impl_stream).await;
    drop(user_impl_events);
    let after_user_implement = read_stage(&ws_back).await;

    let val3_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "/custom:review\n\nThird check ws_back",
                "title": "validator 3",
                "stage": "validate",
                "harness": "claude",
                "workstream_id": ws_back,
            }),
        )
        .await;
    let val3_id = text(&parsed(&val3_spawn), "/sessionId");
    j.alias(&val3_id, "$VAL3_BACK");
    first_turn_done(&c, &val3_id).await;
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": builder_id, "text": "/validate_plan Check again" }),
        )
        .await;
    let after_lead_validate_cmd = read_stage(&ws_back).await;
    first_turn_done(&c, &user_impl.id).await;
    c.send_user_message(
        user_impl.id.clone(),
        "/commit".into(),
        vec![],
        None,
        None,
        None,
    )
    .await
    .expect("send /commit to implement session");
    let after_impl_commit_cmd = read_stage(&ws_back).await;

    hyprlayer_core::store::Db::open(&sandbox.app_data.join("hyprlayer.db"))
        .expect("open db")
        .follow_pr(
            &ws_back,
            Some(&LinkedPr {
                observed: ObservedPr {
                    number: 42,
                    state: PrState::Open,
                },
                head: String::new(),
            }),
            || {},
        )
        .expect("set workstream pr");
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": builder_id, "text": "Address follow-up with PR open" }),
        )
        .await;
    let after_pr_message = read_stage(&ws_back).await;

    let ws_ship = text(
        &create_workstream(&mut j, &c, &project, "Ship guard").await,
        "/item/id",
    );
    j.alias(&ws_ship, "$WS_SHIP");
    let ship_builder = text(
        &parsed(
            &mcp.call(
                "spawn_agent",
                json!({
                    "prompt": "E2E_SHIP_BUILD",
                    "title": "ship builder",
                    "stage": "general",
                    "harness": "claude",
                    "workstream_id": ws_ship,
                }),
            )
            .await,
        ),
        "/sessionId",
    );
    j.alias(&ship_builder, "$SHIP_BUILDER");
    first_turn_done(&c, &ship_builder).await;
    let ship_val = text(
        &parsed(
            &mcp.call(
                "spawn_agent",
                json!({
                    "prompt": "/custom:review\n\nCheck ws_ship",
                    "title": "ship val",
                    "stage": "validate",
                    "harness": "claude",
                    "workstream_id": ws_ship,
                }),
            )
            .await,
        ),
        "/sessionId",
    );
    j.alias(&ship_val, "$SHIP_VAL");
    first_turn_done(&c, &ship_val).await;
    let commit_agent = text(
        &parsed(
            &mcp.call(
                "spawn_agent",
                json!({
                    "prompt": "Commit ws_ship",
                    "title": "commit",
                    "stage": "commit",
                    "harness": "claude",
                    "workstream_id": ws_ship,
                }),
            )
            .await,
        ),
        "/sessionId",
    );
    j.alias(&commit_agent, "$COMMIT_SHIP");
    first_turn_done(&c, &commit_agent).await;
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": ship_builder, "text": "Extra note while committing" }),
        )
        .await;
    let after_commit_message = read_stage(&ws_ship).await;

    j.guard(
        "a person's General chat or non-building slash commands leave validate alone, while the Lead's General builder or any Implement session reverts validate to implement unless a PR is open or commit/ship started",
        after_validate == "validate"
            && after_user_general_start == "validate"
            && after_user_general_message == "validate"
            && after_resume_build == "implement"
            && after_user_implement == "implement"
            && after_lead_validate_cmd == "validate"
            && after_impl_commit_cmd == "validate"
            && after_pr_message == "validate"
            && after_commit_message == "commit",
        json!({
            "afterValidate": after_validate,
            "afterUserGeneralStart": after_user_general_start,
            "afterUserGeneralMessage": after_user_general_message,
            "afterResumeBuild": after_resume_build,
            "afterUserImplement": after_user_implement,
            "afterLeadValidateCmd": after_lead_validate_cmd,
            "afterImplCommitCmd": after_impl_commit_cmd,
            "afterPrMessage": after_pr_message,
            "afterCommitMessage": after_commit_message,
        }),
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

    j.step("retired named-skills-only default refreshes while an edited guardrail stays untouched");
    let old_rule_text = "Use a skill, plugin or workflow only when the user or the project rules name it for that work. Then spawn with stage general and put its slash command on the brief's first line. Otherwise briefs use only hyprlayer's own stage commands, through spawn_agent's stage.";
    update_settings(&mut j, &c, |s| {
        let mut lead = s.agent_control.lead();
        if let Some(rule) = lead.rules.iter_mut().find(|r| r.id == "named-skills-only") {
            rule.text = old_rule_text.into();
        }
        s.agent_control.lead = Some(lead);
    })
    .await;
    let after_retired: hyprlayer_core::settings::AppSettings = serde_json::from_value(
        j.call(&c, Request::GetAppSettings {})
            .await
            .expect("get settings"),
    )
    .expect("decode settings");
    let refreshed_text = after_retired
        .agent_control
        .lead()
        .rules
        .into_iter()
        .find(|r| r.id == "named-skills-only")
        .map(|r| r.text)
        .unwrap_or_default();
    let custom_rule_text = "My custom named-skills-only guardrail.";
    update_settings(&mut j, &c, |s| {
        let mut lead = s.agent_control.lead();
        if let Some(rule) = lead.rules.iter_mut().find(|r| r.id == "named-skills-only") {
            rule.text = custom_rule_text.into();
        }
        s.agent_control.lead = Some(lead);
    })
    .await;
    let after_custom: hyprlayer_core::settings::AppSettings = serde_json::from_value(
        j.call(&c, Request::GetAppSettings {})
            .await
            .expect("get settings"),
    )
    .expect("decode settings");
    let kept_custom = after_custom
        .agent_control
        .lead()
        .rules
        .into_iter()
        .find(|r| r.id == "named-skills-only")
        .map(|r| r.text)
        .unwrap_or_default();
    j.guard(
        "an untouched retired default upgrades to the new validate text, and a user-edited rule stays untouched",
        refreshed_text != old_rule_text
            && refreshed_text.contains("validate")
            && kept_custom == custom_rule_text,
        json!({
            "refreshed": refreshed_text != old_rule_text && refreshed_text.contains("validate"),
            "keptCustom": kept_custom == custom_rule_text,
        }),
    );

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
