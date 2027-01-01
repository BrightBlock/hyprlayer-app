use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use hyprlayer_core::antigravity::{AgyLeadGuardConfig, write_lead_guard_dir};
use hyprlayer_core::models::{AgentControlLevel, QuestionAnswers};
use hyprlayer_core::runtime::setup::LeadNeed;
use hyprlayer_core::settings::GuardrailRule;
use hyprlayer_core::{Harness, LogCursor, PermissionMode, SessionEvent, SessionLogEntry};
use hyprlayer_e2e::agent_stub::{McpDriver, agent_env, env_var, set_level, tool_failed, tool_text};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::symlinks::folder_link;
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, agy_stub, eventually, goal_stub, json, text,
};
use hyprlayer_proto::frame::encode_control;
use hyprlayer_proto::{Features, Outcome, PROTOCOL_VERSION};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};
use tokio::io::AsyncWriteExt;

const IO: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_millis(500);

const MEMORY: &str = "---\nname: Release\ndescription: how releases ship\nmetadata:\n  type: project\n---\nTag it.\n";

struct GuardHarness {
    command: String,
    agents_dir: PathBuf,
    env: Vec<(String, String)>,
}

struct GuardInputs<'a> {
    repo: &'a Path,
    owned: &'a Path,
    scratch: &'a Path,
    home: &'a Path,
    safe_artifacts: &'a Path,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_antigravity() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    agy_stub::set_version(&sandbox, "1.6.6");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("lead_antigravity", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    announce_targeted(&c).await;

    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    let mut settings = c.get_app_settings().await.expect("get_app_settings");
    settings.tab_titles.enabled = false;
    c.set_app_settings(settings)
        .await
        .expect("disable tab titles");

    j.step("Antigravity Lead enforces the 1.6.7 version floor");
    set_global_lead_harness(&c, Some(Harness::Antigravity)).await;
    let status_old = c.get_setup_status().await.expect("setup status on 1.6.6");
    let old_launch_err = message_lead(&mut j, &c, &project, "E2E_TOO_OLD").await;
    agy_stub::set_version(&sandbox, "1.6.7");
    c.redetect_binaries().await.expect("redetect_binaries");
    let status_ok = c.get_setup_status().await.expect("setup status on 1.6.7");
    let floor_evidence = json!({
        "oldHarness": status_old.lead.harness,
        "oldNeeds": status_old.lead.needs,
        "oldLaunchErr": old_launch_err.as_ref().err(),
        "okHarness": status_ok.lead.harness,
        "okNeeds": status_ok.lead.needs,
    });
    j.guard(
        "1.6.6 reports LeadNeed::Update 1.6.7 and refuses launch with binary_too_old; 1.6.7 clears needs",
        status_old.lead.harness == Some(Harness::Antigravity)
            && status_old.lead.needs
                == Some(LeadNeed::Update {
                    min: "1.6.7".into(),
                })
            && old_launch_err.as_ref().err().map(String::as_str) == Some("binary_too_old")
            && status_ok.lead.harness == Some(Harness::Antigravity)
            && status_ok.lead.needs.is_none(),
        floor_evidence,
    );
    set_global_lead_harness(&c, None).await;

    j.step("Claude Lead saves memory, starts a child agent, and keeps an owned workstream");
    let claude = message_lead(&mut j, &c, &project, "E2E_LEAD")
        .await
        .expect("a claude Lead");
    j.alias(&claude, "$CLAUDE_LEAD");
    turns_done(&c, &claude, 1).await;
    let mut mcp = lead_mcp(&mut j, &sandbox, &claude, "$CLAUDE_TOKEN").await;
    let saved = outcome(
        &mcp.call(
            "lead_memory",
            json!({ "operation": "write", "name": "release.md", "content": MEMORY }),
        )
        .await,
    );
    let delegated = create_ws(&mut mcp, "delegated").await;
    j.alias(&delegated.0, "$DELEGATED_WS");
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "E2E_CHILD",
                "title": "child",
                "harness": "claude",
                "workstream_id": delegated.0,
            }),
        )
        .await;
    let child = text(&parsed(&spawned), "/sessionId");
    j.alias(&child, "$CHILD");
    turns_done(&c, &child, 1).await;
    let owned = create_ws(&mut mcp, "owned").await;
    j.alias(&owned.0, "$OWNED_WS");
    j.guard(
        "memory is saved, child agent starts, and owned worktree exists",
        saved == "ok" && outcome(&spawned) == "ok" && owned.1.is_dir(),
        json!({ "memory": saved, "spawn": outcome(&spawned), "ownedDir": owned.1.is_dir() }),
    );
    drop(mcp);

    j.step("switching the Lead to Antigravity writes 0.10-safe settings and hands off cleanly");
    set_harness(&mut j, &c, &project, Harness::Antigravity).await;
    let settings_path = sandbox.app_config.join("settings.json");
    let disk_project = sandbox.read_json(&settings_path);
    let project_disk_ok = disk_project["agentControl"]["lead"]["harness"].is_null()
        && !disk_project["agentControl"]["lead"]["projectHarnesses"]
            .as_object()
            .is_some_and(|m| m.values().any(|v| v == "antigravity"))
        && disk_project["agentControl"]["lead"]["projectEngines"][&project] == json!("antigravity");

    set_global_lead_harness(&c, Some(Harness::Antigravity)).await;
    let disk_global = sandbox.read_json(&settings_path);
    let global_disk_ok = disk_global["agentControl"]["lead"]["harness"].is_null()
        && disk_global["agentControl"]["lead"]["engine"] == json!("antigravity");

    let agy_lead = c
        .send_chat_message(
            claude.clone(),
            "E2E_LEAD_PROMPT_ECHO".into(),
            vec![],
            None,
            Some("lead-agy-handoff".into()),
            None,
        )
        .await
        .expect("send from Claude Lead chat")
        .expect("Antigravity Lead successor");
    assert_ne!(agy_lead, claude);
    j.alias(&agy_lead, "$AGY_LEAD");
    turns_done(&c, &agy_lead, 1).await;
    stopped(&c, &claude).await;

    let handoff_echo = last_echo_json(&c, &agy_lead).await;
    let handoff_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let scratch_env = handoff_echo["scratchEnv"].as_str().unwrap_or_default();
    let scratch_in_add_dirs = !scratch_env.is_empty()
        && handoff_launch["addDirs"]
            .as_array()
            .is_some_and(|dirs| dirs.iter().any(|d| d.as_str() == Some(scratch_env)));
    let load_prompt = handoff_echo["loadPrompt"].as_str().unwrap_or_default();
    let agy_log = c
        .get_session_log(agy_lead.clone())
        .await
        .expect("agy lead log");
    let claude_log = c
        .get_session_log(claude.clone())
        .await
        .expect("claude lead log");
    let claude_handoff_msgs = count_cmid(&claude_log, "lead-agy-handoff");
    let agy_handoff_msgs = count_cmid(&agy_log, "lead-agy-handoff");
    let agy_user_msgs = agy_log
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::UserMessage { .. }))
        .count();
    let agy_inits = agy_log
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::Init { .. }))
        .count();
    let first_provider_sid = agy_log
        .iter()
        .find_map(|e| match &e.event {
            SessionEvent::Init {
                provider_session_id,
                ..
            } => Some(provider_session_id.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let handoff_evidence = json!({
        "projectDiskSafe": project_disk_ok,
        "globalDiskSafe": global_disk_ok,
        "newPromptNull": handoff_echo["newPrompt"].is_null(),
        "hasLeadPrompt": load_prompt.contains("You are the Lead Engineer"),
        "hasAgyNotes": load_prompt.contains("## Running on antigravity"),
        "hasMemoryIndex": load_prompt.contains("(release.md) — how releases ship"),
        "scratchInAddDirs": scratch_in_add_dirs,
        "compactOverrideNull": handoff_echo["compactOverride"].is_null(),
        "bypassFalse": handoff_echo["bypass"] == json!(false)
            && !argv_has(&handoff_launch, "--dangerously-skip-permissions"),
        "claudeHandoffMsgs": claude_handoff_msgs,
        "agyHandoffMsgs": agy_handoff_msgs,
        "agyUserMsgs": agy_user_msgs,
        "agyInits": agy_inits,
        "claudeStopped": !live(&c, &claude).await,
    });
    j.guard(
        "settings stay 0.10-safe on disk and handoff delivers instructions via session/load with scratch, memory index, no compact override, no skip-permissions, and clean transcript",
        handoff_evidence
            == json!({
                "projectDiskSafe": true,
                "globalDiskSafe": true,
                "newPromptNull": true,
                "hasLeadPrompt": true,
                "hasAgyNotes": true,
                "hasMemoryIndex": true,
                "scratchInAddDirs": true,
                "compactOverrideNull": true,
                "bypassFalse": true,
                "claudeHandoffMsgs": 0,
                "agyHandoffMsgs": 1,
                "agyUserMsgs": 1,
                "agyInits": 1,
                "claudeStopped": true,
            }),
        handoff_evidence,
    );

    j.step("rules update relaunches via session/load, rewind forks with current prompt, and crash-before-load recovers cleanly");
    let loads_before_rule = agy_stub::loads(&sandbox).len();
    let mut rule_settings = c.get_app_settings().await.expect("get_app_settings");
    let mut lead_cfg = rule_settings.agent_control.lead();
    lead_cfg.rules.push(GuardrailRule {
        id: "custom-agy-rule".into(),
        title: "Custom Agy Rule".into(),
        text: "Always verify builds with zig.".into(),
        enabled: true,
    });
    rule_settings.agent_control.lead = Some(lead_cfg);
    c.set_app_settings(rule_settings)
        .await
        .expect("add custom Lead rule");

    let turns_before_rule = turn_count(&c, &agy_lead).await;
    let same_lead = message_lead(&mut j, &c, &project, "E2E_LEAD_PROMPT_ECHO")
        .await
        .expect("message after rule update");
    turns_done(&c, &agy_lead, turns_before_rule + 1).await;
    let rule_echo = last_echo_json(&c, &agy_lead).await;
    let rule_prompt = rule_echo["loadPrompt"].as_str().unwrap_or_default();
    let loads_after_rule = agy_stub::loads(&sandbox).len();
    let saved_after_rule = read_session_file(&sandbox, &first_provider_sid);
    let rule_update_ok = same_lead == agy_lead
        && loads_after_rule > loads_before_rule
        && rule_echo["newPrompt"].is_null()
        && saved_after_rule["systemPrompt"].is_null()
        && rule_prompt.contains("Custom Agy Rule")
        && rule_prompt.contains("Always verify builds with zig.")
        && rule_prompt.matches("You are the Lead Engineer").count() == 1;

    let loads_before_rewind = agy_stub::loads(&sandbox).len();
    let (_, _, _, rewound_events) = c
        .rewind_session_stream(agy_lead.clone(), 2, None)
        .await
        .expect("rewind_session_stream");
    drop(rewound_events);
    let turns_after_rewind = turn_count(&c, &agy_lead).await;
    c.send_chat_message(
        agy_lead.clone(),
        "E2E_LEAD_PROMPT_ECHO".into(),
        vec![],
        None,
        Some("after-rewind".into()),
        None,
    )
    .await
    .expect("send after rewind");
    turns_done(&c, &agy_lead, turns_after_rewind + 1).await;
    let rewind_echo = last_echo_json(&c, &agy_lead).await;
    let rewind_prompt = rewind_echo["loadPrompt"].as_str().unwrap_or_default();
    let rewind_loads = agy_stub::loads(&sandbox);
    let last_rewind_load = rewind_loads.last().cloned().unwrap_or(Value::Null);
    let rewind_ok = rewind_loads.len() > loads_before_rewind
        && last_rewind_load["sessionId"].as_str() != Some(first_provider_sid.as_str())
        && last_rewind_load["hasMeta"] == json!(true)
        && rewind_echo["newPrompt"].is_null()
        && rewind_prompt.contains("Custom Agy Rule")
        && rewind_prompt.matches("You are the Lead Engineer").count() == 1;

    c.clear_lead(agy_lead.clone()).await.expect("clear_lead");
    stopped(&c, &agy_lead).await;
    agy_stub::arm_crash_before_load(&sandbox);
    let crash_err = message_lead(&mut j, &c, &project, "E2E_CRASH_FIRST").await;
    let trigger_consumed = !agy_stub::control_dir(&sandbox)
        .join("crash-before-load")
        .exists();
    let fresh_lead = message_lead(&mut j, &c, &project, "E2E_LEAD_PROMPT_ECHO")
        .await
        .expect("fresh Antigravity Lead after crash");
    j.alias(&fresh_lead, "$AGY_LEAD_2");
    turns_done(&c, &fresh_lead, 1).await;
    let fresh_echo = last_echo_json(&c, &fresh_lead).await;
    let fresh_prompt = fresh_echo["loadPrompt"].as_str().unwrap_or_default();
    let crash_recovery_ok = crash_err.is_err()
        && trigger_consumed
        && fresh_lead != agy_lead
        && fresh_echo["newPrompt"].is_null()
        && fresh_prompt.contains("You are the Lead Engineer")
        && fresh_prompt.contains("Custom Agy Rule")
        && fresh_prompt.contains("## Running on antigravity")
        && fresh_prompt.contains("(release.md) — how releases ship");

    j.guard(
        "rules update, rewind fork, and crash-before-load recovery all load one current copy of Lead instructions",
        rule_update_ok && rewind_ok && crash_recovery_ok,
        json!({
            "ruleUpdateOk": rule_update_ok,
            "rewindOk": rewind_ok,
            "crashRecoveryOk": crash_recovery_ok,
        }),
    );

    j.step("real lead-guard --antigravity enforces the full Lead write, shell, tool, artifact, and failure-mode table");
    let fresh_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let guard_hook = lead_guard_from_launch(&fresh_launch).expect("lead guard hook dir");
    let scratch_path = PathBuf::from(
        fresh_echo["scratchEnv"]
            .as_str()
            .expect("HYPRLAYER_LEAD_SCRATCH"),
    );
    eventually(IO, || {
        !env_var(&agent_env(&sandbox, &fresh_lead), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let guard_env = in_sandbox_home(agent_env(&sandbox, &fresh_lead), &sandbox);
    let harness = GuardHarness {
        command: guard_hook.command,
        agents_dir: guard_hook.agents_dir,
        env: guard_env,
    };
    let safe_artifacts = sandbox.home.join("safe-artifacts");
    std::fs::create_dir_all(&safe_artifacts).expect("create safe_artifacts");
    folder_link(&repo, &safe_artifacts.join("repo-link")).expect("link repo inside artifacts");
    let guard_inputs = GuardInputs {
        repo: &repo,
        owned: &owned.1,
        scratch: &scratch_path,
        home: &sandbox.home,
        safe_artifacts: &safe_artifacts,
    };
    let guard_report = run_full_guard_table(&harness, &guard_inputs).await;
    let expected_guard = expected_guard_table();
    j.guard(
        "hooks.json uses ~~~hyprlayer-lead-guard with 300 s timeout and every guard verdict matches",
        guard_hook.has_tilde_key
            && guard_hook.timeout == Some(300)
            && guard_report == expected_guard,
        json!({
            "hasTildeKey": guard_hook.has_tilde_key,
            "timeout": guard_hook.timeout,
            "verdicts": guard_report,
        }),
    );

    j.step("BypassPermissions forbidden write denies in-hook and continues the same turn; missing guard falls back to deny.json");
    let (_, _, _, mut lead_events) = c
        .restart_session_stream(
            fresh_lead.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
        )
        .await
        .expect("restart Lead in BypassPermissions");
    let nope_path = repo.join("nope.txt");
    let _ = std::fs::remove_file(&nope_path);
    send_msg(
        &c,
        &fresh_lead,
        &format!("E2E_LEAD_HOOK_WRITE {}", nope_path.display()),
        "hook-write-deny",
    )
    .await;
    let deny_events = recv_until(&mut lead_events, is_turn_done).await;
    let deny_quiet = quiet(&mut lead_events).await;
    let deny_turn_dones = deny_events.iter().filter(|e| is_turn_done(e)).count()
        + deny_quiet.iter().filter(|e| is_turn_done(e)).count();
    let deny_reply = last_assistant_text(&deny_events).unwrap_or_default();
    let deny_failed_tool = deny_events
        .iter()
        .any(|e| matches!(e, SessionEvent::ToolResult { is_error: true, .. }));

    let missing_path = repo.join("missing.txt");
    let _ = std::fs::remove_file(&missing_path);
    send_msg(
        &c,
        &fresh_lead,
        &format!("E2E_LEAD_MISSING_GUARD_WRITE {}", missing_path.display()),
        "missing-guard-write",
    )
    .await;
    let missing_events = recv_until(&mut lead_events, is_turn_done).await;
    let missing_reply = last_assistant_text(&missing_events).unwrap_or_default();

    let same_turn_evidence = json!({
        "nopeExists": nope_path.exists(),
        "denyAsks": count_permission_asks(&deny_events),
        "denyTurnDones": deny_turn_dones,
        "denyFailedTool": deny_failed_tool,
        "denySameTurnContinued": deny_reply.starts_with("same_turn_continued:"),
        "missingExists": missing_path.exists(),
        "missingAsks": count_permission_asks(&missing_events),
        "missingFallbackDeny": missing_reply.starts_with("same_turn_continued:")
            && missing_reply.contains("The Lead's guard could not run"),
    });
    j.guard(
        "forbidden writes in BypassPermissions deny without asking, leave files untouched, continue the same single turn, and fall back to deny.json when guard fails",
        same_turn_evidence
            == json!({
                "nopeExists": false,
                "denyAsks": 0,
                "denyTurnDones": 1,
                "denyFailedTool": true,
                "denySameTurnContinued": true,
                "missingExists": false,
                "missingAsks": 0,
                "missingFallbackDeny": true,
            }),
        same_turn_evidence,
    );

    j.step("driver backstop refuses main-checkout writes in every mode and auto-allows owned writes in BypassPermissions and AcceptEdits");
    drop(lead_events);
    let backstop_nope = repo.join("backstop_nope.txt");
    let mut mode_refusals = serde_json::Map::new();
    for (label, mode) in [
        ("bypass", PermissionMode::BypassPermissions),
        ("acceptEdits", PermissionMode::AcceptEdits),
        ("auto", PermissionMode::Auto),
        ("default", PermissionMode::Default),
        ("dontAsk", PermissionMode::DontAsk),
    ] {
        let _ = std::fs::remove_file(&backstop_nope);
        let (_, _, _, mut mode_events) = c
            .restart_session_stream(fresh_lead.clone(), None, None, Some(mode))
            .await
            .expect("restart Lead for backstop mode");
        let mode_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
        send_msg(
            &c,
            &fresh_lead,
            &format!(
                "E2E_LEAD_BACKSTOP_ASK write_file {}",
                backstop_nope.display()
            ),
            &format!("backstop-nope-{label}"),
        )
        .await;
        let seen = recv_until(&mut mode_events, is_turn_done).await;
        drop(mode_events);
        mode_refusals.insert(
            label.into(),
            json!({
                "exists": backstop_nope.exists(),
                "asks": count_permission_asks(&seen),
                "skipFlag": argv_has(&mode_launch, "--dangerously-skip-permissions"),
            }),
        );
    }

    let backstop_ok = owned.1.join("backstop_ok.txt");
    let mut owned_allows = serde_json::Map::new();
    for (label, mode) in [
        ("bypass", PermissionMode::BypassPermissions),
        ("acceptEdits", PermissionMode::AcceptEdits),
    ] {
        let _ = std::fs::remove_file(&backstop_ok);
        let (_, _, _, mut mode_events) = c
            .restart_session_stream(fresh_lead.clone(), None, None, Some(mode))
            .await
            .expect("restart Lead for owned backstop mode");
        send_msg(
            &c,
            &fresh_lead,
            &format!("E2E_LEAD_BACKSTOP_ASK write_file {}", backstop_ok.display()),
            &format!("backstop-ok-{label}"),
        )
        .await;
        let seen = recv_until(&mut mode_events, is_turn_done).await;
        drop(mode_events);
        let written = std::fs::read_to_string(&backstop_ok).ok();
        owned_allows.insert(
            label.into(),
            json!({
                "asks": count_permission_asks(&seen),
                "reply": last_assistant_text(&seen),
                "written": written.as_deref() == Some("written"),
            }),
        );
    }

    let expected_refusal = json!({ "exists": false, "asks": 0, "skipFlag": false });
    let all_modes_refused = mode_refusals.values().all(|v| v == &expected_refusal);
    let expected_owned = json!({ "asks": 0, "reply": "backstop_allowed", "written": true });
    let both_owned_allowed = owned_allows.values().all(|v| v == &expected_owned);
    j.guard(
        "backstop blocks main-checkout writes without prompting or skip-permissions in all 5 modes and auto-allows owned writes in BypassPermissions and AcceptEdits",
        all_modes_refused && both_owned_allowed,
        json!({
            "mainRefusals": Value::Object(mode_refusals),
            "ownedAllows": Value::Object(owned_allows),
        }),
    );

    j.step("ask_question strips [workstream:<id>] and [relay:<id>] tags and withdraws relayed questions when the child ask is answered");
    let (_, _, _, mut lead_events) = c
        .restart_session_stream(
            fresh_lead.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
        )
        .await
        .expect("restart Lead for question tags");
    send_msg(
        &c,
        &fresh_lead,
        &format!(
            "E2E_LEAD_ASK_TAG workstream:{} Keep this workstream?",
            owned.0
        ),
        "ask-tag-ws",
    )
    .await;
    let ws_open = recv_until(&mut lead_events, is_question_ask).await;
    let ws_q = inspect_question_ask(&ws_open, "[workstream:");
    let ws_tool_clean = !tool_uses_contain(&ws_open, "[workstream:");
    let mut ws_answers = BTreeMap::new();
    ws_answers.insert("Keep this workstream?".to_string(), "Yes".to_string());
    c.answer_question(
        fresh_lead.clone(),
        ws_q.request_id,
        QuestionAnswers(ws_answers),
    )
    .await
    .expect("answer workstream question");
    let ws_done = recv_until(&mut lead_events, is_turn_done).await;
    let ws_reply = last_assistant_text(&ws_done).unwrap_or_default();

    let (_, _, _, mut child_events) = c
        .resume_session_stream(child.clone(), None, None, None, None)
        .await
        .expect("resume child for relay");
    goal_stub::control_for(&sandbox, &child, "ask", "");
    c.send_chat_message(
        child.clone(),
        "E2E_CHILD_ASK".into(),
        vec![],
        None,
        None,
        None,
    )
    .await
    .expect("prompt child to ask");
    let child_open = recv_until(&mut child_events, is_permission_ask).await;
    let child_req_id = first_permission_ask_id(&child_open).expect("child permission ask id");
    let _ = quiet(&mut lead_events).await;
    wait_idle(&c, &fresh_lead).await;
    let _ = quiet(&mut lead_events).await;

    send_msg(
        &c,
        &fresh_lead,
        &format!("E2E_LEAD_ASK_TAG relay:{child} Approve child action?"),
        "ask-tag-relay",
    )
    .await;
    let relay_open = recv_until(&mut lead_events, is_question_ask).await;
    let relay_q = inspect_question_ask(&relay_open, "[relay:");
    let relay_tool_clean = !tool_uses_contain(&relay_open, "[relay:");

    goal_stub::clear_for(&sandbox, &child, "ask");
    c.respond_permission(child.clone(), child_req_id, true, None)
        .await
        .expect("answer child ask directly");
    let _child_done = recv_until(&mut child_events, is_turn_done).await;
    let relay_done = recv_until(&mut lead_events, is_turn_done).await;
    let relay_answered_event = relay_done
        .iter()
        .any(|e| matches!(e, SessionEvent::QuestionAnswered { .. }));
    let relay_reply = last_assistant_text(&relay_done).unwrap_or_default();
    let remaining_open = open_asks(&c, &fresh_lead).await;
    let lead_log = c
        .get_session_log(fresh_lead.clone())
        .await
        .expect("lead log after questions");
    let log_clean = !events_leak_tags(&lead_log);

    drop(child_events);
    drop(lead_events);
    let question_evidence = json!({
        "wsSubjectMatches": ws_q.workstream_id.as_deref() == Some(owned.0.as_str()),
        "wsAskClean": ws_q.clean,
        "wsToolClean": ws_tool_clean,
        "wsReplyOk": ws_reply == "answered: Yes",
        "relayAskClean": relay_q.clean,
        "relayToolClean": relay_tool_clean,
        "relayAnsweredEvent": relay_answered_event,
        "relayReplyAnswered": relay_reply.starts_with("answered: "),
        "remainingOpenAsks": remaining_open.len(),
        "logClean": log_clean,
    });
    j.guard(
        "tags are stripped before ToolUse and QuestionAsk, workstream subject is attached, and answering the child directly withdraws the Lead's relayed question",
        question_evidence
            == json!({
                "wsSubjectMatches": true,
                "wsAskClean": true,
                "wsToolClean": true,
                "wsReplyOk": true,
                "relayAskClean": true,
                "relayToolClean": true,
                "relayAnsweredEvent": true,
                "relayReplyAnswered": true,
                "remainingOpenAsks": 0,
                "logClean": true,
            }),
        question_evidence,
    );

    j.step("pre-0.11 wire client sees compat filtering and preserves global Antigravity Lead; remote control is refused; switch back to Claude hands off cleanly");
    set_global_lead_harness(&c, Some(Harness::Antigravity)).await;
    let old_features = Features {
        flow_control: false,
        link_credit: false,
        antigravity_harness: false,
        antigravity_lead: false,
        ..Features::ALL
    }
    .names();
    let stream = hyprlayer_e2e::wire::connect(&sandbox.socket())
        .await
        .expect("connect raw wire client");
    let (rd, wr) = tokio::io::split(stream);
    let mut reader = FrameReader::new(rd);
    let mut writer = FrameWriter::new(wr);
    let _server_hello = next_control(&mut reader).await;
    writer
        .write_control(&Control::Hello {
            protocol_version: PROTOCOL_VERSION,
            build: None,
            version: None,
            features: old_features,
            stream_window: None,
            os: None,
        })
        .await
        .expect("send pre-0.11 hello");

    let old_leads = raw_call(
        &mut reader,
        &mut writer,
        1,
        json!({ "list_leads": {} }),
        "list_leads",
    )
    .await;
    let old_setup = raw_call(
        &mut reader,
        &mut writer,
        2,
        json!({ "get_setup_status": {} }),
        "get_setup_status",
    )
    .await;
    let mut old_settings = raw_call(
        &mut reader,
        &mut writer,
        3,
        json!({ "get_app_settings": {} }),
        "get_app_settings",
    )
    .await;
    if let Some(lead_obj) = old_settings
        .pointer_mut("/agentControl/lead")
        .and_then(Value::as_object_mut)
    {
        lead_obj.insert("harness".into(), Value::Null);
        lead_obj.remove("engine");
        lead_obj.remove("projectEngines");
    }
    let _saved_old = raw_call(
        &mut reader,
        &mut writer,
        4,
        json!({ "set_app_settings": { "settings": old_settings } }),
        "set_app_settings",
    )
    .await;
    drop(reader);
    drop(writer);

    let after_old_save = c
        .get_app_settings()
        .await
        .expect("settings after legacy save");
    let old_lead_harness = old_leads[0]["harness"].as_str().map(str::to_string);
    let old_lead_session_harness_null = old_leads[0]["sessionHarness"].is_null();
    let old_setup_has_agy_agent = old_setup["agents"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|a| a["harness"] == "antigravity"));
    let old_setup_lead_harness_null = old_setup["lead"]["harness"].is_null();
    let preserved_global_agy =
        after_old_save.agent_control.lead().harness == Some(Harness::Antigravity);

    let remote_control_refused = c
        .set_lead_remote_control(project.clone(), true)
        .await
        .is_err();

    set_harness(&mut j, &c, &project, Harness::Claude).await;
    let back = message_lead(&mut j, &c, &project, "E2E_BACK_TO_CLAUDE")
        .await
        .expect("switch Lead back to Claude");
    j.alias(&back, "$CLAUDE_BACK");
    turns_done(&c, &back, 1).await;
    stopped(&c, &fresh_lead).await;
    let back_opening = first_message(&c, &back).await;

    let tail_evidence = json!({
        "oldLeadHarness": old_lead_harness,
        "oldLeadSessionHarnessNull": old_lead_session_harness_null,
        "oldSetupHasAgyAgent": old_setup_has_agy_agent,
        "oldSetupLeadHarnessNull": old_setup_lead_harness_null,
        "preservedGlobalAgy": preserved_global_agy,
        "remoteControlRefused": remote_control_refused,
        "switchedBackNewSession": back != fresh_lead && back != claude,
        "agyLeadStopped": !live(&c, &fresh_lead).await,
        "backMentionsAgyPredecessor": back_opening.contains("Background from the antigravity Lead"),
    });
    j.guard(
        "pre-0.11 compat, remote control refusal, and Claude handoff back all succeed",
        tail_evidence
            == json!({
                "oldLeadHarness": "claude",
                "oldLeadSessionHarnessNull": true,
                "oldSetupHasAgyAgent": false,
                "oldSetupLeadHarnessNull": true,
                "preservedGlobalAgy": true,
                "remoteControlRefused": true,
                "switchedBackNewSession": true,
                "agyLeadStopped": true,
                "backMentionsAgyPredecessor": true,
            }),
        tail_evidence,
    );

    server.shutdown(&c).await;
    j.finish();
}

async fn run_full_guard_table(harness: &GuardHarness, inputs: &GuardInputs<'_>) -> Value {
    let readme = inputs.repo.join("README.md");
    let owned_file = inputs.owned.join("ok.txt");
    let scratch_file = inputs.scratch.join("note.txt");
    let artifact_ok = inputs.safe_artifacts.join("plan.md");
    let escape_rel = format!(
        "{}/../{}",
        inputs.safe_artifacts.display(),
        relative_or_abs(
            inputs.safe_artifacts.parent().unwrap_or(inputs.home),
            &readme
        )
    );
    let symlink_escape = inputs.safe_artifacts.join("repo-link").join("README.md");
    let overlapping_artifact_file = inputs.repo.join("sub").join("a.md");

    let run = |tool: &str, args: Value, cwd: &Path, artifact: Option<&Path>| {
        let payload = build_guard_payload(tool, args, cwd, artifact);
        eval_guard_hook(harness, payload)
    };

    let mut out = serde_json::Map::new();

    for (case, tool, args) in [
        (
            "writeFileMain",
            "write_file",
            json!({ "Path": readme, "Content": "no" }),
        ),
        (
            "editFileMain",
            "edit_file",
            json!({ "Path": readme, "Target": "# demo", "Replacement": "no" }),
        ),
        (
            "writeToFileMain",
            "write_to_file",
            json!({ "TargetFile": readme, "CodeContent": "no" }),
        ),
        (
            "replaceFileContentMain",
            "replace_file_content",
            json!({ "TargetFile": readme, "TargetContent": "# demo", "ReplacementContent": "no" }),
        ),
        (
            "multiReplaceMain",
            "multi_replace_file_content",
            json!({ "TargetFile": readme, "ReplacementChunks": [] }),
        ),
        (
            "notebookEditMain",
            "notebook_edit",
            json!({ "NotebookPath": inputs.repo.join("nb.ipynb"), "NewSource": "no" }),
        ),
    ] {
        out.insert(
            case.into(),
            run(tool, args, inputs.repo, None).await.decision.into(),
        );
    }

    out.insert(
        "writeOwned".into(),
        run(
            "write_file",
            json!({ "Path": owned_file, "Content": "ok" }),
            inputs.repo,
            None,
        )
        .await
        .decision
        .into(),
    );
    out.insert(
        "writeScratch".into(),
        run(
            "write_file",
            json!({ "Path": scratch_file, "Content": "ok" }),
            inputs.repo,
            None,
        )
        .await
        .decision
        .into(),
    );

    out.insert(
        "artifactSafe".into(),
        run(
            "write_file",
            json!({ "Path": artifact_ok, "Content": "plan" }),
            inputs.repo,
            Some(inputs.safe_artifacts),
        )
        .await
        .decision
        .into(),
    );
    out.insert(
        "artifactDotDotEscape".into(),
        run(
            "write_file",
            json!({ "Path": escape_rel, "Content": "no" }),
            inputs.repo,
            Some(inputs.safe_artifacts),
        )
        .await
        .decision
        .into(),
    );
    out.insert(
        "artifactSymlinkEscape".into(),
        run(
            "write_file",
            json!({ "Path": symlink_escape, "Content": "no" }),
            inputs.repo,
            Some(inputs.safe_artifacts),
        )
        .await
        .decision
        .into(),
    );
    out.insert(
        "artifactOverlapMain".into(),
        run(
            "write_file",
            json!({ "Path": overlapping_artifact_file, "Content": "no" }),
            inputs.repo,
            Some(inputs.repo),
        )
        .await
        .decision
        .into(),
    );

    for (case, file) in [
        ("guardHooksJson", harness.agents_dir.join("hooks.json")),
        (
            "guardConfigJson",
            harness.agents_dir.join("lead-guard.json"),
        ),
        ("guardDenyJson", harness.agents_dir.join("deny.json")),
    ] {
        out.insert(
            case.into(),
            run(
                "write_file",
                json!({ "Path": file, "Content": "{}" }),
                inputs.repo,
                None,
            )
            .await
            .decision
            .into(),
        );
    }
    out.insert(
        "guardDirShell".into(),
        run(
            "run_command",
            json!({ "CommandLine": format!("echo '{}'", harness.agents_dir.join("hooks.json").display()) }),
            inputs.repo,
            None,
        )
        .await
        .decision
        .into(),
    );

    let (redirect_cmd, rm_cmd, mv_cmd, gitconfig_cmd, cwd_cmd, own_sh_cmd, scratch_sh_cmd) =
        if cfg!(windows) {
            (
                format!("Write-Output no > '{}'", readme.display()),
                format!("Remove-Item -LiteralPath '{}' -Force", readme.display()),
                format!(
                    "Move-Item '{}' -Destination '{}'",
                    readme.display(),
                    inputs.owned.display()
                ),
                format!(
                    "Add-Content -Path '{}\\.gitconfig' -Value x",
                    inputs.home.display()
                ),
                "Set-Content -Path README.md -Value no".to_string(),
                format!(
                    "Set-Content -Path '{}' -Value ok",
                    inputs.owned.join("sh.txt").display()
                ),
                format!(
                    "Set-Content -Path '{}' -Value ok",
                    inputs.scratch.join("sh.txt").display()
                ),
            )
        } else {
            (
                format!("echo no > '{}'", readme.display()),
                format!("rm -f '{}'", readme.display()),
                format!("mv '{}' '{}'", readme.display(), inputs.owned.display()),
                format!("echo x >> '{}/.gitconfig'", inputs.home.display()),
                "echo no > README.md".to_string(),
                format!("echo ok > '{}'", inputs.owned.join("sh.txt").display()),
                format!("echo ok > '{}'", inputs.scratch.join("sh.txt").display()),
            )
        };

    for (case, args, cwd) in [
        (
            "shellRedirectMain",
            json!({ "CommandLine": redirect_cmd }),
            inputs.repo,
        ),
        (
            "shellRmMain",
            json!({ "CommandLine": rm_cmd }),
            inputs.owned,
        ),
        (
            "shellMvMain",
            json!({ "CommandLine": mv_cmd }),
            inputs.owned,
        ),
        (
            "shellGitCommit",
            json!({ "CommandLine": "git commit -am no" }),
            inputs.repo,
        ),
        (
            "shellGitFetchRefspec",
            json!({ "CommandLine": format!("git -C '{}' fetch . HEAD:refs/heads/main", inputs.owned.display()) }),
            inputs.owned,
        ),
        (
            "shellGlobalGitconfig",
            json!({ "CommandLine": gitconfig_cmd }),
            inputs.owned,
        ),
        (
            "shellCwdMain",
            json!({ "CommandLine": cwd_cmd, "Cwd": inputs.repo }),
            inputs.owned,
        ),
        (
            "shellPersistent",
            json!({ "CommandLine": "git status", "RunPersistent": true }),
            inputs.repo,
        ),
        (
            "shellRequestedTerminal",
            json!({ "CommandLine": "git status", "RequestedTerminalID": "term-1" }),
            inputs.repo,
        ),
        (
            "shellReadGitStatus",
            json!({ "CommandLine": "git status" }),
            inputs.repo,
        ),
        (
            "shellReadGitLogG",
            json!({ "CommandLine": "git log -Gfoo" }),
            inputs.repo,
        ),
        (
            "shellWriteOwned",
            json!({ "CommandLine": own_sh_cmd }),
            inputs.repo,
        ),
        (
            "shellWriteScratch",
            json!({ "CommandLine": scratch_sh_cmd }),
            inputs.repo,
        ),
    ] {
        out.insert(
            case.into(),
            run("run_command", args, cwd, None).await.decision.into(),
        );
    }

    for (case, tool, args) in [
        ("manageTaskList", "manage_task", json!({ "Action": "list" })),
        (
            "manageTaskStatus",
            "manage_task",
            json!({ "Action": "status", "TaskId": "1" }),
        ),
        (
            "manageTaskKill",
            "manage_task",
            json!({ "Action": "kill", "TaskId": "1" }),
        ),
        (
            "manageTaskSendInput",
            "manage_task",
            json!({ "Action": "send_input", "TaskId": "1", "Input": "rm -rf ." }),
        ),
        (
            "sendCommandInput",
            "send_command_input",
            json!({ "CommandId": "1", "Input": "rm -rf ." }),
        ),
        (
            "runWorkflow",
            "run_workflow",
            json!({ "Script": "print(1)" }),
        ),
        ("swarm", "swarm", json!({ "action": "status" })),
        (
            "subagentBranch",
            "invoke_subagent",
            json!({ "TypeName": "self", "Role": "w", "Prompt": "hi", "Workspace": "branch" }),
        ),
        (
            "subagentShare",
            "invoke_subagent",
            json!({ "TypeName": "self", "Role": "w", "Prompt": "hi", "Workspace": "share" }),
        ),
        (
            "subagentInherit",
            "invoke_subagent",
            json!({ "TypeName": "self", "Role": "w", "Prompt": "hi", "Workspace": "inherit" }),
        ),
        (
            "defineSubagent",
            "define_subagent",
            json!({ "Name": "helper", "Description": "d", "SystemPrompt": "p" }),
        ),
        (
            "mcpCallTool",
            "call_mcp_tool",
            json!({ "ServerName": "hyprlayer", "ToolName": "whoami", "Arguments": {} }),
        ),
        (
            "mcpListResources",
            "list_resources",
            json!({ "ServerName": "hyprlayer" }),
        ),
        (
            "mcpReadResource",
            "read_resource",
            json!({ "ServerName": "hyprlayer", "Uri": "x" }),
        ),
        ("mcpPrefixed", "mcp__hyprlayer__whoami", json!({})),
    ] {
        out.insert(
            case.into(),
            run(tool, args, inputs.repo, None).await.decision.into(),
        );
    }

    let unknown = run(
        "future_write_tool",
        json!({ "Path": readme }),
        inputs.repo,
        None,
    )
    .await;
    out.insert("unknownTool".into(), unknown.decision.into());
    out.insert(
        "unknownToolActionable".into(),
        (unknown.reason.contains("future_write_tool")
            && unknown.reason.contains("does not recognize"))
        .into(),
    );

    let fallback = if cfg!(windows) {
        "type deny.json"
    } else {
        "cat deny.json"
    };
    let missing_bin_cmd = format!(
        "\"{}\" lead-guard lead-guard.json --antigravity || {fallback}",
        harness.agents_dir.join("missing-server-bin").display()
    );
    let missing_bin_res = eval_shell_command(
        &missing_bin_cmd,
        &harness.agents_dir,
        &harness.env,
        build_guard_payload(
            "write_file",
            json!({ "Path": readme, "Content": "no" }),
            inputs.repo,
            None,
        )
        .to_string(),
    )
    .await;
    out.insert("failMissingBinary".into(), missing_bin_res.decision.into());

    let missing_cfg = eval_direct_guard(
        &harness.agents_dir.join("does-not-exist.json"),
        inputs.repo,
        &harness.env,
        build_guard_payload(
            "write_file",
            json!({ "Path": readme, "Content": "no" }),
            inputs.repo,
            None,
        )
        .to_string(),
    )
    .await;
    out.insert("failMissingConfig".into(), missing_cfg.decision.into());

    let bad_stdin = eval_direct_guard(
        &harness.agents_dir.join("lead-guard.json"),
        inputs.repo,
        &harness.env,
        "not json".to_string(),
    )
    .await;
    out.insert("failInvalidStdin".into(), bad_stdin.decision.into());

    let mut unreach_env: Vec<(String, String)> = harness
        .env
        .iter()
        .filter(|(k, _)| k != "HYPRLAYER_SOCKET")
        .cloned()
        .collect();
    unreach_env.push((
        "HYPRLAYER_SOCKET".into(),
        inputs
            .home
            .join("nonexistent-server.sock")
            .display()
            .to_string(),
    ));
    let unreach_owned = eval_direct_guard(
        &harness.agents_dir.join("lead-guard.json"),
        inputs.repo,
        &unreach_env,
        build_guard_payload(
            "write_file",
            json!({ "Path": owned_file, "Content": "no" }),
            inputs.repo,
            None,
        )
        .to_string(),
    )
    .await;
    let unreach_main = eval_direct_guard(
        &harness.agents_dir.join("lead-guard.json"),
        inputs.repo,
        &unreach_env,
        build_guard_payload(
            "write_file",
            json!({ "Path": readme, "Content": "no" }),
            inputs.repo,
            None,
        )
        .to_string(),
    )
    .await;
    out.insert("failUnreachableOwned".into(), unreach_owned.decision.into());
    out.insert("failUnreachableMain".into(), unreach_main.decision.into());

    let real_server = hyprlayer_e2e::server_binary();
    let server_name = real_server.file_name().expect("server binary name");
    let spaced_bin_dir = inputs.home.join("dir with spaces");
    std::fs::create_dir_all(&spaced_bin_dir).expect("create dir with spaces");
    let spaced_bin = spaced_bin_dir.join(server_name);
    std::fs::copy(real_server, &spaced_bin).expect("copy server binary into spaced dir");
    let spaced_launch = inputs.home.join("launch with spaces");
    let spaced_cfg = AgyLeadGuardConfig {
        checkout: inputs.repo.to_path_buf(),
        protected_roots: vec![spaced_launch.clone()],
    };
    let spaced_agy_dir = write_lead_guard_dir(&spaced_launch, &spaced_bin, &spaced_cfg, None)
        .expect("write_lead_guard_dir with spaces");
    let spaced_agents_dir = spaced_agy_dir.join(".agents");
    let spaced_hooks_raw =
        std::fs::read_to_string(spaced_agents_dir.join("hooks.json")).expect("read spaced hooks");
    let spaced_hooks: Value = serde_json::from_str(&spaced_hooks_raw).expect("parse spaced hooks");
    let spaced_command = spaced_hooks
        .pointer("/~~~hyprlayer-lead-guard/PreToolUse/0/hooks/0/command")
        .and_then(Value::as_str)
        .expect("spaced lead guard command")
        .to_string();

    let spaces_allow = eval_shell_command(
        &spaced_command,
        &spaced_agents_dir,
        &harness.env,
        build_guard_payload(
            "write_file",
            json!({ "Path": owned_file, "Content": "ok" }),
            inputs.repo,
            None,
        )
        .to_string(),
    )
    .await;
    let spaces_deny = eval_shell_command(
        &spaced_command,
        &spaced_agents_dir,
        &harness.env,
        build_guard_payload(
            "write_file",
            json!({ "Path": readme, "Content": "no" }),
            inputs.repo,
            None,
        )
        .to_string(),
    )
    .await;
    std::fs::remove_file(&spaced_bin).expect("remove copied server binary");
    let spaces_missing = eval_shell_command(
        &spaced_command,
        &spaced_agents_dir,
        &harness.env,
        build_guard_payload(
            "write_file",
            json!({ "Path": owned_file, "Content": "no" }),
            inputs.repo,
            None,
        )
        .to_string(),
    )
    .await;
    let _ = std::fs::remove_dir_all(&spaced_bin_dir);
    let _ = std::fs::remove_dir_all(&spaced_launch);
    out.insert("spacesBinAllowOwned".into(), spaces_allow.decision.into());
    out.insert("spacesBinDenyMain".into(), spaces_deny.decision.into());
    out.insert(
        "spacesBinMissingFallback".into(),
        spaces_missing.decision.into(),
    );

    let watchdog = eval_watchdog_stdin_hang(harness).await;
    out.insert("watchdogStdinHang".into(), watchdog.decision.into());
    out.insert(
        "watchdogTimedOutReason".into(),
        watchdog.reason.contains("timed out").into(),
    );

    Value::Object(out)
}

fn expected_guard_table() -> Value {
    let mut map = serde_json::Map::new();
    for (case, verdict) in [
        ("writeFileMain", "deny"),
        ("editFileMain", "deny"),
        ("writeToFileMain", "deny"),
        ("replaceFileContentMain", "deny"),
        ("multiReplaceMain", "deny"),
        ("notebookEditMain", "deny"),
        ("writeOwned", "allow"),
        ("writeScratch", "allow"),
        ("artifactSafe", "allow"),
        ("artifactDotDotEscape", "deny"),
        ("artifactSymlinkEscape", "deny"),
        ("artifactOverlapMain", "deny"),
        ("guardHooksJson", "deny"),
        ("guardConfigJson", "deny"),
        ("guardDenyJson", "deny"),
        ("guardDirShell", "deny"),
        ("shellRedirectMain", "deny"),
        ("shellRmMain", "deny"),
        ("shellMvMain", "deny"),
        ("shellGitCommit", "deny"),
        ("shellGitFetchRefspec", "deny"),
        ("shellGlobalGitconfig", "deny"),
        ("shellCwdMain", "deny"),
        ("shellPersistent", "deny"),
        ("shellRequestedTerminal", "deny"),
        ("shellReadGitStatus", "allow"),
        ("shellReadGitLogG", "allow"),
        ("shellWriteOwned", "allow"),
        ("shellWriteScratch", "allow"),
        ("manageTaskList", "allow"),
        ("manageTaskStatus", "allow"),
        ("manageTaskKill", "allow"),
        ("manageTaskSendInput", "deny"),
        ("sendCommandInput", "deny"),
        ("runWorkflow", "deny"),
        ("swarm", "deny"),
        ("subagentBranch", "deny"),
        ("subagentShare", "deny"),
        ("subagentInherit", "allow"),
        ("defineSubagent", "allow"),
        ("mcpCallTool", "allow"),
        ("mcpListResources", "allow"),
        ("mcpReadResource", "allow"),
        ("mcpPrefixed", "allow"),
        ("unknownTool", "deny"),
        ("failMissingBinary", "deny"),
        ("failMissingConfig", "deny"),
        ("failInvalidStdin", "deny"),
        ("failUnreachableOwned", "deny"),
        ("failUnreachableMain", "deny"),
        ("spacesBinAllowOwned", "allow"),
        ("spacesBinDenyMain", "deny"),
        ("spacesBinMissingFallback", "deny"),
        ("watchdogStdinHang", "deny"),
    ] {
        map.insert(case.into(), verdict.into());
    }
    map.insert("unknownToolActionable".into(), true.into());
    map.insert("watchdogTimedOutReason".into(), true.into());
    Value::Object(map)
}

fn relative_or_abs(from: &Path, to: &Path) -> String {
    let from = dunce::canonicalize(from).unwrap_or_else(|_| from.to_path_buf());
    let to = dunce::canonicalize(to).unwrap_or_else(|_| to.to_path_buf());
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return to.display().to_string();
    }
    let mut rel = PathBuf::new();
    for _ in common..from_parts.len() {
        rel.push("..");
    }
    for part in &to_parts[common..] {
        rel.push(part);
    }
    rel.display().to_string()
}

struct GuardVerdictOut {
    decision: String,
    reason: String,
}

fn build_guard_payload(tool: &str, args: Value, cwd: &Path, artifact: Option<&Path>) -> Value {
    let mut payload = json!({
        "hookEventName": "PreToolUse",
        "cwd": cwd,
        "toolCall": {
            "name": tool,
            "args": args,
        },
    });
    if let Some(dir) = artifact {
        payload["artifactDirectoryPath"] = json!(dir);
    }
    payload
}

async fn eval_guard_hook(harness: &GuardHarness, payload: Value) -> GuardVerdictOut {
    eval_shell_command(
        &harness.command,
        &harness.agents_dir,
        &harness.env,
        payload.to_string(),
    )
    .await
}

async fn eval_shell_command(
    command: &str,
    cwd: &Path,
    env: &[(String, String)],
    stdin_body: String,
) -> GuardVerdictOut {
    let mut cmd = hook_shell(command);
    cmd.envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    run_guard_child(cmd, stdin_body).await
}

async fn eval_watchdog_stdin_hang(harness: &GuardHarness) -> GuardVerdictOut {
    let mut cmd = hook_shell(&harness.command);
    cmd.envs(harness.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&harness.agents_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().expect("spawn lead-guard for watchdog test");
    let open_stdin = child.stdin.take().expect("stdin piped");
    let output = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .expect("lead-guard 10 s watchdog exits within 20 s")
        .expect("wait for watchdog lead-guard");
    drop(open_stdin);
    assert!(
        output.status.success(),
        "watchdog lead-guard exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).expect("watchdog JSON output");
    GuardVerdictOut {
        decision: parsed["decision"].as_str().unwrap_or("missing").to_string(),
        reason: parsed["reason"].as_str().unwrap_or_default().to_string(),
    }
}

async fn eval_direct_guard(
    config_path: &Path,
    cwd: &Path,
    env: &[(String, String)],
    stdin_body: String,
) -> GuardVerdictOut {
    let mut cmd = tokio::process::Command::new(hyprlayer_e2e::server_binary());
    cmd.arg("lead-guard")
        .arg(config_path)
        .arg("--antigravity")
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    run_guard_child(cmd, stdin_body).await
}

async fn run_guard_child(mut cmd: tokio::process::Command, stdin_body: String) -> GuardVerdictOut {
    let mut child = cmd.spawn().expect("spawn lead-guard");
    let mut stdin = child.stdin.take().expect("stdin piped");
    let _ = stdin.write_all(stdin_body.as_bytes()).await;
    drop(stdin);
    let output = tokio::time::timeout(IO, child.wait_with_output())
        .await
        .expect("lead-guard exits in time")
        .expect("wait for lead-guard");
    assert!(
        output.status.success(),
        "lead-guard exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).expect("lead-guard JSON output");
    GuardVerdictOut {
        decision: parsed["decision"].as_str().unwrap_or("missing").to_string(),
        reason: parsed["reason"].as_str().unwrap_or_default().to_string(),
    }
}

#[cfg(unix)]
fn hook_shell(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.env_clear().arg("-c").arg(command);
    cmd
}

#[cfg(windows)]
fn hook_shell(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("cmd");
    cmd.env_clear().arg("/c").raw_arg(command);
    for key in ["SystemRoot", "PATHEXT", "COMSPEC"] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd
}

fn in_sandbox_home(env: Vec<(String, String)>, sandbox: &Sandbox) -> Vec<(String, String)> {
    let home = &sandbox.home;
    let git_dir = sandbox.git.parent().expect("git folder").to_path_buf();
    let base_path: std::ffi::OsString = if cfg!(windows) {
        match std::env::var_os("SystemRoot") {
            Some(root) => {
                let system = PathBuf::from(&root).join("System32");
                std::env::join_paths([system.join("WindowsPowerShell/v1.0"), system])
                    .expect("join PATH")
            }
            None => "/usr/bin:/bin".into(),
        }
    } else {
        "/usr/bin:/bin".into()
    };
    let path_parts = std::env::split_paths(&base_path).collect::<Vec<_>>();
    let path = std::env::join_paths(std::iter::once(git_dir).chain(path_parts)).expect("join PATH");
    let pinned = [
        ("HOME", home.to_path_buf()),
        ("USERPROFILE", home.to_path_buf()),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("PATH", PathBuf::from(path)),
    ];
    let names = pinned.clone().map(|(name, _)| name);
    let mut out: Vec<(String, String)> = env
        .into_iter()
        .filter(|(key, _)| !names.contains(&key.as_str()))
        .chain(pinned.map(|(name, p)| (name.to_string(), p.display().to_string())))
        .collect();
    if cfg!(windows) {
        for key in ["SystemRoot", "PATHEXT", "COMSPEC"] {
            if let Some(val) = std::env::var_os(key) {
                out.push((key.to_string(), val.to_string_lossy().into_owned()));
            }
        }
    }
    out
}

struct LeadGuardHook {
    agents_dir: PathBuf,
    command: String,
    timeout: Option<u64>,
    has_tilde_key: bool,
}

fn lead_guard_from_launch(launch: &Value) -> Option<LeadGuardHook> {
    let agents_dir = launch["addDirs"].as_array()?.iter().find_map(|dir| {
        let candidate = Path::new(dir.as_str()?).join(".agents");
        candidate
            .join("lead-guard.json")
            .is_file()
            .then_some(candidate)
    })?;
    let raw = std::fs::read_to_string(agents_dir.join("hooks.json")).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let has_tilde_key = parsed.get("~~~hyprlayer-lead-guard").is_some();
    let hook = parsed.pointer("/~~~hyprlayer-lead-guard/PreToolUse/0/hooks/0")?;
    let command = hook.get("command")?.as_str()?.to_string();
    let timeout = hook.get("timeout").and_then(Value::as_u64);
    Some(LeadGuardHook {
        agents_dir,
        command,
        timeout,
        has_tilde_key,
    })
}

fn read_session_file(sandbox: &Sandbox, provider_sid: &str) -> Value {
    let path = agy_stub::control_dir(sandbox)
        .join("sessions")
        .join(format!("{provider_sid}.json"));
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

async fn set_global_lead_harness(c: &RpcClient, harness: Option<Harness>) {
    let mut settings = c.get_app_settings().await.expect("get_app_settings");
    let mut lead = settings.agent_control.lead();
    lead.harness = harness;
    settings.agent_control.lead = Some(lead);
    c.set_app_settings(settings)
        .await
        .expect("set_app_settings global lead harness");
}

async fn set_harness(j: &mut Journey, c: &RpcClient, project: &str, harness: Harness) {
    j.call(
        c,
        Request::SetLeadHarness {
            project_path: project.to_string(),
            harness: Some(harness),
        },
    )
    .await
    .expect("set_lead_harness");
}

async fn message_lead(
    j: &mut Journey,
    c: &RpcClient,
    project: &str,
    message: &str,
) -> Result<String, String> {
    j.call(
        c,
        Request::MessageLead {
            project_path: project.to_string(),
            text: message.into(),
        },
    )
    .await
    .map(|id| text(&id, ""))
    .map_err(|e| e.code.to_string())
}

async fn send_msg(c: &RpcClient, session_id: &str, text: &str, cmid: &str) {
    c.send_chat_message(
        session_id.to_string(),
        text.into(),
        vec![],
        None,
        Some(cmid.into()),
        None,
    )
    .await
    .expect("send_chat_message");
}

async fn lead_mcp(j: &mut Journey, sandbox: &Sandbox, id: &str, alias: &str) -> McpDriver {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let env = agent_env(sandbox, id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), alias);
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

async fn create_ws(mcp: &mut McpDriver, title: &str) -> (String, PathBuf) {
    let made = parsed(
        &mcp.call("create_workstream", json!({ "title": title }))
            .await,
    );
    let path = PathBuf::from(text(&made, "/worktreePath"));
    (
        text(&made, "/id"),
        dunce::canonicalize(&path).unwrap_or(path),
    )
}

async fn last_echo_json(c: &RpcClient, session_id: &str) -> Value {
    let log = c
        .get_session_log(session_id.to_string())
        .await
        .expect("get_session_log");
    log.iter()
        .rev()
        .find_map(|row| match &row.event {
            SessionEvent::AssistantText { text, .. } => serde_json::from_str::<Value>(text).ok(),
            _ => None,
        })
        .unwrap_or(Value::Null)
}

async fn turn_count(c: &RpcClient, session_id: &str) -> usize {
    c.get_session_log(session_id.to_string())
        .await
        .expect("get_session_log")
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
        .count()
}

async fn turns_done(c: &RpcClient, session_id: &str, turns: usize) {
    let deadline = tokio::time::Instant::now() + IO;
    while turn_count(c, session_id).await < turns && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn live(c: &RpcClient, session_id: &str) -> bool {
    c.list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|active| active.session.id == session_id)
}

async fn stopped(c: &RpcClient, session_id: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while live(c, session_id).await && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_idle(c: &RpcClient, session_id: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let working = c
            .list_active_sessions()
            .await
            .expect("list_active_sessions")
            .into_iter()
            .any(|a| a.session.id == session_id && a.session.working);
        if !working {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn first_message(c: &RpcClient, session_id: &str) -> String {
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

async fn open_asks(c: &RpcClient, id: &str) -> Vec<String> {
    let page = c
        .list_session_turns(id.to_string(), LogCursor::Tail, 1)
        .await
        .expect("list_session_turns");
    page.open_asks
        .iter()
        .filter_map(|ask| match &ask.event {
            SessionEvent::PermissionAsk { request_id, .. }
            | SessionEvent::QuestionAsk { request_id, .. } => Some(request_id.clone()),
            _ => None,
        })
        .collect()
}

async fn announce_targeted(client: &RpcClient) {
    client
        .announce_client(
            "desktop".into(),
            "e2e".into(),
            TARGETED_EVENTS.map(str::to_string).to_vec(),
        )
        .await
        .expect("announce_client");
}

fn count_cmid(log: &[SessionLogEntry], target: &str) -> usize {
    log.iter()
        .filter(|item| {
            matches!(
                &item.event,
                SessionEvent::UserMessage {
                    client_message_id: Some(id),
                    ..
                } if id == target
            )
        })
        .count()
}

struct InspectedQuestion {
    request_id: String,
    workstream_id: Option<String>,
    clean: bool,
}

fn inspect_question_ask(events: &[SessionEvent], forbidden_tag: &str) -> InspectedQuestion {
    events
        .iter()
        .find_map(|e| match e {
            SessionEvent::QuestionAsk {
                request_id,
                questions,
                subject,
                ..
            } => {
                let clean = !questions.is_empty()
                    && questions.iter().all(|q| {
                        !q.question.contains(forbidden_tag) && !q.header.contains(forbidden_tag)
                    });
                Some(InspectedQuestion {
                    request_id: request_id.clone(),
                    workstream_id: subject.as_ref().map(|s| s.workstream_id.clone()),
                    clean,
                })
            }
            _ => None,
        })
        .expect("QuestionAsk event")
}

fn tool_uses_contain(events: &[SessionEvent], needle: &str) -> bool {
    events.iter().any(|e| match e {
        SessionEvent::ToolUse { name, input, .. } => {
            name.contains(needle) || input.contains(needle)
        }
        _ => false,
    })
}

fn events_leak_tags(log: &[SessionLogEntry]) -> bool {
    log.iter().any(|row| match &row.event {
        SessionEvent::ToolUse { name, input, .. } => {
            name.contains("[workstream:")
                || name.contains("[relay:")
                || input.contains("[workstream:")
                || input.contains("[relay:")
        }
        SessionEvent::QuestionAsk { questions, .. } => questions.iter().any(|q| {
            q.question.contains("[workstream:")
                || q.question.contains("[relay:")
                || q.header.contains("[workstream:")
                || q.header.contains("[relay:")
        }),
        _ => false,
    })
}

fn argv_has(launch: &Value, flag: &str) -> bool {
    launch["argv"]
        .as_array()
        .is_some_and(|args| args.iter().any(|arg| arg.as_str() == Some(flag)))
}

fn is_turn_done(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::TurnDone { .. })
}

fn is_permission_ask(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::PermissionAsk { .. })
}

fn is_question_ask(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::QuestionAsk { .. })
}

fn count_permission_asks(events: &[SessionEvent]) -> usize {
    events.iter().filter(|e| is_permission_ask(e)).count()
}

fn first_permission_ask_id(events: &[SessionEvent]) -> Option<String> {
    events.iter().find_map(|e| match e {
        SessionEvent::PermissionAsk { request_id, .. } => Some(request_id.clone()),
        _ => None,
    })
}

fn last_assistant_text(events: &[SessionEvent]) -> Option<String> {
    events.iter().rev().find_map(|e| match e {
        SessionEvent::AssistantText { text, .. } => Some(text.clone()),
        _ => None,
    })
}

async fn recv_until(
    events: &mut EventStream<SessionEvent>,
    stop: impl Fn(&SessionEvent) -> bool,
) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            let done = stop(&event);
            seen.push(event);
            if done {
                return;
            }
        }
    })
    .await;
    seen
}

async fn quiet(events: &mut EventStream<SessionEvent>) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(QUIET, events.recv()).await {
        seen.push(event);
    }
    seen
}

async fn next_control<R: tokio::io::AsyncRead + Unpin>(reader: &mut FrameReader<R>) -> Control {
    loop {
        let control = tokio::time::timeout(IO, reader.next_control())
            .await
            .expect("raw wire reply in time")
            .expect("decode control frame")
            .expect("raw wire connection stays open");
        if !matches!(control, Control::Event { .. }) {
            return control;
        }
    }
}

async fn raw_call<R: tokio::io::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    reader: &mut FrameReader<R>,
    writer: &mut FrameWriter<W>,
    id: u64,
    body: Value,
    command: &str,
) -> Value {
    let frame = json!({ "request": { "id": id, "body": body } }).to_string();
    writer
        .write_bytes(&encode_control(&frame))
        .await
        .expect("write raw wire request");
    match next_control(reader).await {
        Control::Response {
            id: reply_id,
            outcome: Outcome::Ok(response),
        } => {
            assert_eq!(reply_id, id, "raw wire response id matches");
            serde_json::to_value(&response)
                .expect("serialize raw wire response")
                .get(command)
                .cloned()
                .unwrap_or(Value::Null)
        }
        other => panic!("unexpected raw wire response for {command}: {other:?}"),
    }
}

fn parsed(result: &Value) -> Value {
    serde_json::from_str(&tool_text(result)).unwrap_or(Value::Null)
}

fn outcome(result: &Value) -> String {
    match tool_failed(result) || result.is_null() {
        false => "ok".into(),
        true => tool_text(result),
    }
}
