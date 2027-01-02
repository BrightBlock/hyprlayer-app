use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use hyprlayer_core::agent::LeadGuardConfig;
use hyprlayer_core::agents::{AgentOverlay, AgentRule, AgentRuleAction};
use hyprlayer_core::antigravity::guard::user_antigravity_mcp_rule;
use hyprlayer_core::antigravity::{AskAction, write_lead_guard_dir};
use hyprlayer_core::models::{
    ActionKind, AgentControlLevel, PtyAgent, PtyAgentState, QuestionAnswers,
};
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::runtime::setup::LeadNeed;
use hyprlayer_core::settings::{GuardrailRule, LeadPermissionMode};
use hyprlayer_core::{Harness, LogCursor, PermissionMode, SessionEvent, SessionLogEntry, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, PTY_AGY, PTY_CLAUDE, PTY_CODEX, agent_env, appears, env_var, install, launch_log,
    launch_pty, set_engine, set_level, tool_failed, tool_text, update_settings,
};
use hyprlayer_e2e::fake_gh::{self, FakePr, open_pr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::symlinks::folder_link;
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, agy_stub, codex_lead_stub, eventually, goal_stub,
    json, server_binary, text,
};
use hyprlayer_proto::frame::encode_control;
use hyprlayer_proto::{Features, Outcome, PROTOCOL_VERSION};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};
use tokio::io::AsyncWriteExt;

const IO: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_millis(500);

const MEMORY: &str = "---\nname: Release\ndescription: how releases ship\nmetadata:\n  type: project\n---\nTag it.\n";

const PTY_OPENCODE: &str = r#"#!/bin/sh
dir="$(dirname "$0")/../agent-control/${HYPRLAYER_TERMINAL_ID:-opencode}"
mkdir -p "$dir"
for a in "$@"; do printf '%s\n' "$a"; done > "$dir/argv"
env | grep -E '^HYPRLAYER_' > "$dir/env"
printf 'opencode ready\n'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/stdin.log"
done
"#;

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
    folder_link(&repo, safe_artifacts.join("repo-link")).expect("link repo inside artifacts");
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
    let mut plan_not_auto = serde_json::Map::new();
    for (label, mode, echo_acp_mode) in [
        ("bypass", PermissionMode::BypassPermissions, "default"),
        ("acceptEdits", PermissionMode::AcceptEdits, "default"),
        ("auto", PermissionMode::Auto, "auto"),
        ("default", PermissionMode::Default, "default"),
        ("dontAsk", PermissionMode::DontAsk, "default"),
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
        send_msg(
            &c,
            &fresh_lead,
            &format!("E2E_LEAD_MODE_UPDATE {echo_acp_mode}"),
            &format!("mode-echo-{label}"),
        )
        .await;
        let echo_seen = recv_until(&mut mode_events, is_turn_done).await;
        let echo_changes = echo_seen
            .iter()
            .filter(|e| matches!(e, SessionEvent::PermissionModeChanged { .. }))
            .count();
        let echo_active_mode = c
            .list_active_sessions()
            .await
            .expect("list_active_sessions after mode echo")
            .into_iter()
            .find(|a| a.session.id == fresh_lead)
            .and_then(|a| a.session.permission_mode);

        send_msg(
            &c,
            &fresh_lead,
            "E2E_LEAD_MODE_UPDATE plan",
            &format!("mode-plan-{label}"),
        )
        .await;
        let plan_seen = recv_until(&mut mode_events, is_turn_done).await;
        let plan_changed = plan_seen.iter().any(|e| {
            matches!(
                e,
                SessionEvent::PermissionModeChanged {
                    mode: PermissionMode::Plan
                }
            )
        });
        let plan_active_mode = c
            .list_active_sessions()
            .await
            .expect("list_active_sessions after move to plan")
            .into_iter()
            .find(|a| a.session.id == fresh_lead)
            .and_then(|a| a.session.permission_mode);

        if matches!(
            mode,
            PermissionMode::BypassPermissions | PermissionMode::AcceptEdits
        ) {
            let owned_plan_path = owned.1.join(format!("plan_ask_{label}.txt"));
            let _ = std::fs::remove_file(&owned_plan_path);
            send_msg(
                &c,
                &fresh_lead,
                &format!(
                    "E2E_LEAD_BACKSTOP_ASK write_file {}",
                    owned_plan_path.display()
                ),
                &format!("plan-ask-{label}"),
            )
            .await;
            let plan_ask_open = recv_until(&mut mode_events, is_permission_ask).await;
            let ask_count = count_permission_asks(&plan_ask_open);
            let req_id = first_permission_ask_id(&plan_ask_open).expect("plan ask request id");
            let untouched_before = !owned_plan_path.exists();
            c.respond_permission(fresh_lead.clone(), req_id, false, None)
                .await
                .expect("deny plan write ask");
            let _plan_ask_done = recv_until(&mut mode_events, is_turn_done).await;
            plan_not_auto.insert(
                label.into(),
                json!(ask_count == 1 && untouched_before && !owned_plan_path.exists()),
            );
        }

        drop(mode_events);
        mode_refusals.insert(
            label.into(),
            json!({
                "exists": backstop_nope.exists(),
                "asks": count_permission_asks(&seen),
                "skipFlag": argv_has(&mode_launch, "--dangerously-skip-permissions"),
                "modeEchoKept": echo_changes == 0 && echo_active_mode == Some(mode),
                "movedToPlan": plan_changed && plan_active_mode == Some(PermissionMode::Plan),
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

    let expected_refusal = json!({
        "exists": false,
        "asks": 0,
        "skipFlag": false,
        "modeEchoKept": true,
        "movedToPlan": true,
    });
    let all_modes_refused = mode_refusals.values().all(|v| v == &expected_refusal);
    let both_plan_not_auto =
        plan_not_auto.len() == 2 && plan_not_auto.values().all(|v| v == &json!(true));
    let expected_owned = json!({ "asks": 0, "reply": "backstop_allowed", "written": true });
    let both_owned_allowed = owned_allows.values().all(|v| v == &expected_owned);
    j.guard(
        "backstop blocks main-checkout writes without prompting or skip-permissions in all 5 modes, keeps echoed modes while applying real mode changes (stopping auto-approval in Plan), and auto-allows owned writes in BypassPermissions and AcceptEdits",
        all_modes_refused && both_plan_not_auto && both_owned_allowed,
        json!({
            "mainRefusals": Value::Object(mode_refusals),
            "planAskNotAutoApproved": Value::Object(plan_not_auto),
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

    j.step("hyprlayer MCP tools auto-allow across all 6 modes on Lead and child chat while unknown/other MCP tools still prompt and ask-mode message_lead still hits server review");
    let (child_agy, _, _, mut child_agy_ev) = c
        .start_stage_session_stream(
            owned.0.clone(),
            Stage::General,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Default),
                client_message_id: Some("child-agy-mcp-init".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start child Antigravity chat");
    j.alias(&child_agy.id, "$CHILD_AGY_MCP");
    c.launch_and_converse(child_agy.id.clone())
        .await
        .expect("launch child Antigravity chat");
    let _ = recv_until(&mut child_agy_ev, is_turn_done).await;
    drop(child_agy_ev);

    let lead_mcp_matrix = probe_mcp_all_modes(&c, &fresh_lead, "lead").await;
    let child_mcp_matrix = probe_mcp_all_modes(&c, &child_agy.id, "child").await;
    let expected_mcp_matrix = expected_mcp_mode_matrix();

    let agy_user_settings = sandbox
        .home
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json");
    std::fs::create_dir_all(
        agy_user_settings
            .parent()
            .expect("agy user settings parent"),
    )
    .expect("create agy user settings dir");

    std::fs::write(
        &agy_user_settings,
        json!({
            "permissions": {
                "deny": ["mcp(hyprlayer/archive_workstream)"],
                "ask": ["mcp(hyprlayer/commit_workstream)"],
            }
        })
        .to_string(),
    )
    .expect("write agy user settings (per-tool deny/ask)");

    let (_, _, _, mut lead_auto_ev) = c
        .restart_session_stream(fresh_lead.clone(), None, None, Some(PermissionMode::Auto))
        .await
        .expect("restart Lead in Auto for user settings check");
    let user_rules_lead_auto = json!({
        "archivePrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_auto_ev, "mcp__hyprlayer__archive_workstream {}", "us-la-arch-p").await,
        "archiveCall": run_mcp_probe(&c, &fresh_lead, &mut lead_auto_ev, "call_mcp_tool hyprlayer/archive_workstream", "us-la-arch-c").await,
        "commitPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_auto_ev, "mcp__hyprlayer__commit_workstream {}", "us-la-comm-p").await,
        "commitCall": run_mcp_probe(&c, &fresh_lead, &mut lead_auto_ev, "call_mcp_tool hyprlayer/commit_workstream", "us-la-comm-c").await,
        "createPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_auto_ev, "mcp__hyprlayer__create_workstream {}", "us-la-create-p").await,
        "createCall": run_mcp_probe(&c, &fresh_lead, &mut lead_auto_ev, "call_mcp_tool hyprlayer/create_workstream", "us-la-create-c").await,
    });
    drop(lead_auto_ev);

    let (_, _, _, mut lead_bypass_ev) = c
        .restart_session_stream(
            fresh_lead.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
        )
        .await
        .expect("restart Lead in Bypass for user settings check");
    let user_rules_lead_bypass = json!({
        "archivePrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_bypass_ev, "mcp__hyprlayer__archive_workstream {}", "us-lb-arch-p").await,
        "archiveCall": run_mcp_probe(&c, &fresh_lead, &mut lead_bypass_ev, "call_mcp_tool hyprlayer/archive_workstream", "us-lb-arch-c").await,
        "commitPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_bypass_ev, "mcp__hyprlayer__commit_workstream {}", "us-lb-comm-p").await,
        "createPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_bypass_ev, "mcp__hyprlayer__create_workstream {}", "us-lb-create-p").await,
    });
    drop(lead_bypass_ev);

    let (_, _, _, mut child_auto_ev) = c
        .restart_session_stream(child_agy.id.clone(), None, None, Some(PermissionMode::Auto))
        .await
        .expect("restart child in Auto for user settings check");
    let user_rules_child_auto = json!({
        "archivePrefixed": run_mcp_probe(&c, &child_agy.id, &mut child_auto_ev, "mcp__hyprlayer__archive_workstream {}", "us-ca-arch-p").await,
        "archiveCall": run_mcp_probe(&c, &child_agy.id, &mut child_auto_ev, "call_mcp_tool hyprlayer/archive_workstream", "us-ca-arch-c").await,
        "commitPrefixed": run_mcp_probe(&c, &child_agy.id, &mut child_auto_ev, "mcp__hyprlayer__commit_workstream {}", "us-ca-comm-p").await,
        "commitCall": run_mcp_probe(&c, &child_agy.id, &mut child_auto_ev, "call_mcp_tool hyprlayer/commit_workstream", "us-ca-comm-c").await,
        "createPrefixed": run_mcp_probe(&c, &child_agy.id, &mut child_auto_ev, "mcp__hyprlayer__create_workstream {}", "us-ca-create-p").await,
        "createCall": run_mcp_probe(&c, &child_agy.id, &mut child_auto_ev, "call_mcp_tool hyprlayer/create_workstream", "us-ca-create-c").await,
    });
    drop(child_auto_ev);

    let (_, _, _, mut lead_da_ev) = c
        .restart_session_stream(
            fresh_lead.clone(),
            None,
            None,
            Some(PermissionMode::DontAsk),
        )
        .await
        .expect("restart Lead in DontAsk for user settings check");
    let user_rules_lead_dont_ask = json!({
        "commitPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_da_ev, "mcp__hyprlayer__commit_workstream {}", "us-lda-comm-p").await,
        "commitCall": run_mcp_probe(&c, &fresh_lead, &mut lead_da_ev, "call_mcp_tool hyprlayer/commit_workstream", "us-lda-comm-c").await,
        "createPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_da_ev, "mcp__hyprlayer__create_workstream {}", "us-lda-create-p").await,
    });
    drop(lead_da_ev);

    let (_, _, _, mut child_da_ev) = c
        .restart_session_stream(
            child_agy.id.clone(),
            None,
            None,
            Some(PermissionMode::DontAsk),
        )
        .await
        .expect("restart child in DontAsk for user settings check");
    let user_rules_child_dont_ask = json!({
        "commitPrefixed": run_mcp_probe(&c, &child_agy.id, &mut child_da_ev, "mcp__hyprlayer__commit_workstream {}", "us-cda-comm-p").await,
        "commitCall": run_mcp_probe(&c, &child_agy.id, &mut child_da_ev, "call_mcp_tool hyprlayer/commit_workstream", "us-cda-comm-c").await,
        "createPrefixed": run_mcp_probe(&c, &child_agy.id, &mut child_da_ev, "mcp__hyprlayer__create_workstream {}", "us-cda-create-p").await,
    });
    drop(child_da_ev);

    let ask_dont_ask_names_rule = matches!(
        user_antigravity_mcp_rule(
            std::slice::from_ref(&agy_user_settings),
            "mcp__hyprlayer__commit_workstream",
            None,
            true,
        ),
        Some(AskAction::AutoDeny(ref reason))
            if reason.contains("mcp(hyprlayer/commit_workstream)")
                && reason.contains("Don't ask")
    );

    std::fs::write(
        &agy_user_settings,
        json!({
            "permissions": {
                "deny": ["mcp(hyprlayer)"],
            }
        })
        .to_string(),
    )
    .expect("write agy user settings (deny server)");
    let (_, _, _, mut lead_srv_ev) = c
        .restart_session_stream(fresh_lead.clone(), None, None, Some(PermissionMode::Auto))
        .await
        .expect("restart Lead in Auto for server-wide user rules");
    let user_rules_deny_server = json!({
        "createPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_srv_ev, "mcp__hyprlayer__create_workstream {}", "us-ds-create-p").await,
        "whoamiCall": run_mcp_probe(&c, &fresh_lead, &mut lead_srv_ev, "call_mcp_tool hyprlayer/whoami", "us-ds-whoami-c").await,
    });

    std::fs::write(
        &agy_user_settings,
        json!({
            "permissions": {
                "ask": ["mcp(hyprlayer/*)"],
            }
        })
        .to_string(),
    )
    .expect("write agy user settings (ask wildcard)");
    let user_rules_ask_wildcard = json!({
        "createPrefixed": run_mcp_probe(&c, &fresh_lead, &mut lead_srv_ev, "mcp__hyprlayer__create_workstream {}", "us-aw-create-p").await,
        "whoamiCall": run_mcp_probe(&c, &fresh_lead, &mut lead_srv_ev, "call_mcp_tool hyprlayer/whoami", "us-aw-whoami-c").await,
    });
    drop(lead_srv_ev);
    std::fs::remove_file(&agy_user_settings).expect("remove agy user settings");

    let user_settings_rules = json!({
        "leadAuto": user_rules_lead_auto,
        "leadBypass": user_rules_lead_bypass,
        "childAuto": user_rules_child_auto,
        "leadDontAsk": user_rules_lead_dont_ask,
        "childDontAsk": user_rules_child_dont_ask,
        "askDontAskNamesRule": ask_dont_ask_names_rule,
        "denyServer": user_rules_deny_server,
        "askWildcard": user_rules_ask_wildcard,
    });
    let expected_user_settings_rules = json!({
        "leadAuto": {
            "archivePrefixed": "denied",
            "archiveCall": "denied",
            "commitPrefixed": "asked",
            "commitCall": "asked",
            "createPrefixed": "allowed",
            "createCall": "allowed",
        },
        "leadBypass": {
            "archivePrefixed": "denied",
            "archiveCall": "denied",
            "commitPrefixed": "asked",
            "createPrefixed": "allowed",
        },
        "childAuto": {
            "archivePrefixed": "denied",
            "archiveCall": "denied",
            "commitPrefixed": "asked",
            "commitCall": "asked",
            "createPrefixed": "allowed",
            "createCall": "allowed",
        },
        "leadDontAsk": {
            "commitPrefixed": "denied",
            "commitCall": "denied",
            "createPrefixed": "allowed",
        },
        "childDontAsk": {
            "commitPrefixed": "denied",
            "commitCall": "denied",
            "createPrefixed": "allowed",
        },
        "askDontAskNamesRule": true,
        "denyServer": {
            "createPrefixed": "denied",
            "whoamiCall": "denied",
        },
        "askWildcard": {
            "createPrefixed": "asked",
            "whoamiCall": "asked",
        },
    });

    let _ = c.kill_session(child_agy.id.clone()).await;
    stopped(&c, &child_agy.id).await;

    let peer_repo = sandbox.fixture_repo("peer-repo", &[("README.md", "# peer\n")]);
    let peer_proj = c
        .import_project(
            sandbox.as_given(&peer_repo).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("import peer-repo");
    let peer_path = peer_proj.path;
    c.set_lead_harness(peer_path.clone(), Some(Harness::Claude))
        .await
        .expect("set peer-repo Lead harness");
    let peer_lead = c
        .message_lead(peer_path.clone(), "E2E_PEER_LEAD".into())
        .await
        .expect("start peer-repo Lead");
    j.alias(&peer_lead, "$PEER_LEAD");
    turns_done(&c, &peer_lead, 1).await;

    let tok_before_default =
        env_var(&agent_env(&sandbox, &fresh_lead), "HYPRLAYER_AGENT_TOKEN").to_string();
    let (_, _, _, mut default_lead_ev) = c
        .restart_session_stream(
            fresh_lead.clone(),
            None,
            None,
            Some(PermissionMode::Default),
        )
        .await
        .expect("restart Lead in Default mode for cross-project check");
    let ask_msg_prefixed = run_mcp_probe(
        &c,
        &fresh_lead,
        &mut default_lead_ev,
        "mcp__hyprlayer__message_lead {}",
        "ask-mode-msg-lead-prefixed",
    )
    .await;
    let ask_msg_call = run_mcp_probe(
        &c,
        &fresh_lead,
        &mut default_lead_ev,
        "call_mcp_tool hyprlayer/message_lead",
        "ask-mode-msg-lead-call",
    )
    .await;
    drop(default_lead_ev);

    let mut default_mcp = lead_mcp_after(
        &mut j,
        &sandbox,
        &fresh_lead,
        "$AGY_DEFAULT_TOKEN",
        &tok_before_default,
    )
    .await;
    let ask_sent = parsed(
        &default_mcp
            .call(
                "message_lead",
                json!({
                    "project": "peer-repo",
                    "summary": "Check peer API schema.",
                    "text": "Which fields does peer-repo expose?",
                }),
            )
            .await,
    );
    let ask_msg_id = text(&ask_sent, "/id");
    j.alias(&ask_msg_id, "$ASK_PEER_MSG");
    let ask_in_reviews = c
        .list_lead_reviews()
        .await
        .expect("list_lead_reviews")
        .iter()
        .any(|r| r.message.id == ask_msg_id && r.reason.as_str() == "modes");
    drop(default_mcp);
    let _ = c.kill_session(peer_lead.clone()).await;
    stopped(&c, &peer_lead).await;
    c.remove_project(peer_path, false)
        .await
        .expect("remove peer-repo");

    let mcp_auto_evidence = json!({
        "leadMatrix": lead_mcp_matrix,
        "childMatrix": child_mcp_matrix,
        "userSettingsRules": user_settings_rules,
        "askModeMessageLeadPrefixed": ask_msg_prefixed,
        "askModeMessageLeadCall": ask_msg_call,
        "askModeServerState": ask_sent["state"],
        "askModeServerReview": ask_sent["review"],
        "askModeInReviews": ask_in_reviews,
    });
    j.guard(
        "known hyprlayer MCP tools auto-allow in all 6 modes on Lead and child chat, user Antigravity settings.json deny/ask rules override auto-allow, unknown/other MCP tools ask (or deny in DontAsk), and Default-mode message_lead still waits in server review",
        lead_mcp_matrix == expected_mcp_matrix
            && child_mcp_matrix == expected_mcp_matrix
            && user_settings_rules == expected_user_settings_rules
            && ask_msg_prefixed == "allowed"
            && ask_msg_call == "allowed"
            && ask_sent["state"] == json!("waiting")
            && ask_sent["review"] == json!("modes")
            && ask_in_reviews,
        mcp_auto_evidence,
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
        .is_err_and(|e| {
            e.message
                .contains("Antigravity can't share a chat that runs inside Hyprlayer yet.")
        });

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
    let spaced_cfg = LeadGuardConfig {
        checkout: inputs.repo.to_path_buf(),
        protected_roots: vec![spaced_launch.clone()],
    };
    for unconfigured in [Harness::Opencode, Harness::Claude, Harness::Codex] {
        let refusal = hyprlayer_server::hook::check_lead_ask(
            unconfigured,
            &spaced_cfg,
            None,
            "read_file",
            None,
            inputs.repo,
        );
        assert!(
            refusal.as_deref().is_some_and(|r| r.contains("refused")),
            "check_lead_ask for {unconfigured:?} must refuse fail-closed, got {refusal:?}"
        );
    }
    let opencode_guard = tokio::process::Command::new(real_server)
        .arg("lead-guard")
        .arg(&spaced_launch)
        .arg("--opencode")
        .env_clear()
        .current_dir(inputs.repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn lead-guard --opencode");
    let mut opencode_guard = opencode_guard;
    if let Some(mut stdin) = opencode_guard.stdin.take() {
        let _ = stdin
            .write_all(
                build_guard_payload(
                    "read_file",
                    json!({ "Path": owned_file }),
                    inputs.repo,
                    None,
                )
                .to_string()
                .as_bytes(),
            )
            .await;
    }
    let opencode_out = tokio::time::timeout(IO, opencode_guard.wait_with_output())
        .await
        .expect("lead-guard --opencode exits in time")
        .expect("wait for lead-guard --opencode");
    assert!(
        !opencode_out.status.success(),
        "lead-guard --opencode must exit non-zero"
    );
    let opencode_json: Value =
        serde_json::from_slice(&opencode_out.stdout).expect("lead-guard --opencode JSON");
    assert_eq!(opencode_json["decision"].as_str(), Some("deny"));
    assert_eq!(
        opencode_json
            .pointer("/hookSpecificOutput/permissionDecision")
            .and_then(Value::as_str),
        Some("deny")
    );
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

fn refusal_line(result: &Value) -> String {
    match tool_failed(result) || result.is_null() {
        false => "ok".into(),
        true => tool_text(result)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string(),
    }
}

async fn lead_mcp_after(
    j: &mut Journey,
    sandbox: &Sandbox,
    id: &str,
    alias: &str,
    not_token: &str,
) -> McpDriver {
    eventually(IO, || {
        let env = agent_env(sandbox, id);
        let now = env_var(&env, "HYPRLAYER_AGENT_TOKEN");
        !now.is_empty() && now != not_token
    })
    .await;
    let env = agent_env(sandbox, id);
    j.alias(env_var(&env, "HYPRLAYER_AGENT_TOKEN"), alias);
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

async fn finish_notice_count(c: &RpcClient, lead_id: &str, child_id: &str) -> usize {
    c.get_session_log(lead_id.to_string())
        .await
        .expect("get_session_log")
        .iter()
        .filter(|row| match &row.event {
            SessionEvent::UserMessage { text, .. } => {
                text.contains("[from hyprlayer")
                    && text.contains(child_id)
                    && text.contains("finished its turn")
            }
            _ => false,
        })
        .count()
}

async fn wait_finish_notices(c: &RpcClient, lead_id: &str, child_id: &str, wanted: usize) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if finish_notice_count(c, lead_id, child_id).await >= wanted {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn wait_session_working(c: &RpcClient, session_id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let working = c
            .list_active_sessions()
            .await
            .expect("list_active_sessions")
            .into_iter()
            .any(|a| a.session.id == session_id && a.session.working);
        if working {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn wait_log_contains(c: &RpcClient, session_id: &str, needle: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let found = c
            .get_session_log(session_id.to_string())
            .await
            .expect("get_session_log")
            .iter()
            .any(|row| match &row.event {
                SessionEvent::UserMessage { text, .. }
                | SessionEvent::AssistantText { text, .. } => text.contains(needle),
                _ => false,
            });
        if found {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn wait_merge_kind(c: &RpcClient, project: &str, ws_id: &str, wanted: &str) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        let lines = c
            .list_merge_lines(project.to_string())
            .await
            .expect("list_merge_lines");
        let line = serde_json::to_value(lines.first()).expect("encode merge line");
        let state = ["inLine", "out"]
            .iter()
            .flat_map(|part| line[part].as_array().into_iter().flatten())
            .find(|e| e["workstreamId"] == json!(ws_id))
            .map(|e| text(e, "/state/kind"))
            .unwrap_or_default();
        if state == wanted || tokio::time::Instant::now() > deadline {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_antigravity_orchestration() {
    let mut sandbox = Sandbox::new();
    let gh_state = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let _bare = fake_gh::github(&mut sandbox, &gh_state, &repo);
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(&codex_home).expect("codex home");
    std::fs::write(codex_home.join("auth.json"), "{}").expect("codex auth.json");
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    agy_stub::set_version(&sandbox, "1.6.7");
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let pty_codex = install(&sandbox, "pty-codex", PTY_CODEX);
    let pty_agy = install(&sandbox, "pty-agy", PTY_AGY);
    let pty_opencode = install(&sandbox, "pty-opencode", PTY_OPENCODE);

    let mut j = Journey::new("lead_antigravity_orchestration", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    announce_targeted(&c).await;

    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, "claude-code", &pty_claude, &[]).await;
    set_engine(&mut j, &c, "codex", &pty_codex, &[]).await;
    set_engine(&mut j, &c, "antigravity", &pty_agy, &[]).await;
    set_engine(&mut j, &c, "opencode", &pty_opencode, &[]).await;
    update_settings(&mut j, &c, |s| {
        s.tab_titles.enabled = false;
        s.agent_control.max_live_children = 32;
        s.providers.opencode.default_model = Some("opencode/stub-free".into());
        let mut lead = s.agent_control.lead();
        lead.harness = Some(Harness::Antigravity);
        lead.permission_mode = LeadPermissionMode(Some(PermissionMode::BypassPermissions));
        lead.max_live_children = 32;
        s.agent_control.lead = Some(lead);
    })
    .await;
    c.set_scripts(
        project.clone(),
        ScriptSettings {
            check: Some("echo ok".into()),
            ..Default::default()
        },
    )
    .await
    .expect("set check script");

    let lead = message_lead(&mut j, &c, &project, "E2E_LEAD")
        .await
        .expect("start Antigravity Lead");
    j.alias(&lead, "$AGY_LEAD");
    turns_done(&c, &lead, 1).await;
    let mut mcp = lead_mcp(&mut j, &sandbox, &lead, "$AGY_TOKEN_1").await;

    j.step("Antigravity Lead spawns all 4 providers as chat sessions and as PTY agents, and enforces carries_stage");
    let ws_all = create_ws(&mut mcp, "all-providers").await;
    j.alias(&ws_all.0, "$WS_ALL");
    let mut chat_results = serde_json::Map::new();
    let mut chat_ids = Vec::new();
    for (provider, model) in [
        ("claude", None),
        ("codex", None),
        ("antigravity", None),
        ("opencode", Some("opencode/stub-free")),
    ] {
        let mut args = json!({
            "prompt": format!("E2E_CHAT_{}", provider.to_uppercase()),
            "title": format!("chat-{provider}"),
            "harness": provider,
            "workstream_id": ws_all.0,
        });
        if let Some(m) = model {
            args["model"] = json!(m);
        }
        let res = mcp.call("spawn_agent", args).await;
        let ok = refusal_line(&res);
        let sid = text(&parsed(&res), "/sessionId");
        j.alias(&sid, format!("$CHAT_{}", provider.to_uppercase()));
        if !sid.is_empty() {
            turns_done(&c, &sid, 1).await;
        }
        let done = !sid.is_empty() && turn_count(&c, &sid).await >= 1;
        chat_results.insert(provider.into(), json!({ "spawn": ok, "turnDone": done }));
        if !sid.is_empty() {
            chat_ids.push(sid);
        }
    }

    let mut pty_results = serde_json::Map::new();
    let mut pty_ids = Vec::new();
    for engine in ["claude-code", "codex", "antigravity", "opencode"] {
        let res = mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": format!("E2E_PTY_{engine}"),
                    "title": format!("pty-{engine}"),
                    "stage": "general",
                    "terminal_engine": engine,
                    "workstream_id": ws_all.0,
                }),
            )
            .await;
        let ok = refusal_line(&res);
        let tid = text(&parsed(&res), "/terminalId");
        j.alias(&tid, format!("$PTY_{}", engine.to_uppercase()));
        let launched = !tid.is_empty() && appears(&launch_log(&sandbox, &tid).join("argv")).await;
        pty_results.insert(
            engine.into(),
            json!({ "spawn": ok, "hasTerminalId": !tid.is_empty(), "launched": launched }),
        );
        if !tid.is_empty() {
            pty_ids.push(tid);
        }
    }

    let mut stage_pty_results = serde_json::Map::new();
    for engine in ["claude-code", "codex", "antigravity", "opencode"] {
        let res = mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": format!("E2E_PLAN_{engine}"),
                    "stage": "plan",
                    "terminal_engine": engine,
                    "workstream_id": ws_all.0,
                }),
            )
            .await;
        let status = refusal_line(&res);
        let tid = text(&parsed(&res), "/terminalId");
        if !tid.is_empty() {
            pty_ids.push(tid);
        }
        stage_pty_results.insert(
            engine.into(),
            json!({
                "ok": status == "ok",
                "refusedStage": status.starts_with("agent_control_denied:") && status.contains("plan stage"),
            }),
        );
    }

    for tid in pty_ids {
        let _ = mcp.call("kill_agent", json!({ "terminal_id": tid })).await;
    }
    for sid in chat_ids {
        let _ = mcp.call("kill_agent", json!({ "session_id": sid })).await;
    }

    let all_chats_ok = chat_results
        .values()
        .all(|v| *v == json!({ "spawn": "ok", "turnDone": true }));
    let all_ptys_ok = pty_results
        .values()
        .all(|v| *v == json!({ "spawn": "ok", "hasTerminalId": true, "launched": true }));
    let stage_pty_ok = stage_pty_results["claude-code"]
        == json!({ "ok": true, "refusedStage": false })
        && ["codex", "antigravity", "opencode"]
            .iter()
            .all(|e| stage_pty_results[*e] == json!({ "ok": false, "refusedStage": true }));
    j.guard(
        "all 4 providers start as chat and PTY children, claude-code PTY carries plan stage, and codex/antigravity/opencode PTY refuse plan stage",
        all_chats_ok && all_ptys_ok && stage_pty_ok,
        json!({
            "chat": Value::Object(chat_results),
            "pty": Value::Object(pty_results),
            "ptyPlan": Value::Object(stage_pty_results),
        }),
    );

    j.step("full child interaction lifecycle: read_agent, queued & interrupt message_agent, wake_when, read_prompt + answer_prompt/answer_question, stop, resume, archive");
    let ws_life = create_ws(&mut mcp, "lifecycle").await;
    j.alias(&ws_life.0, "$WS_LIFE");
    let child_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "E2E_LIFE_INIT",
                "title": "life-child",
                "harness": "claude",
                "workstream_id": ws_life.0,
            }),
        )
        .await;
    let child = text(&parsed(&child_spawn), "/sessionId");
    j.alias(&child, "$LIFE_CHILD");
    turns_done(&c, &child, 1).await;

    let read_res = mcp.call("read_agent", json!({ "session_id": child })).await;
    let read_ok = !tool_failed(&read_res) && tool_text(&read_res).contains("E2E_LIFE_INIT");

    let turns_before_q = turn_count(&c, &child).await;
    let q_msg = refusal_line(
        &mcp.call(
            "message_agent",
            json!({ "session_id": child, "text": "E2E_QUEUED_MSG" }),
        )
        .await,
    );
    turns_done(&c, &child, turns_before_q + 1).await;
    let queued_landed = wait_log_contains(&c, &child, "E2E_QUEUED_MSG").await;

    goal_stub::control_for(&sandbox, &child, "slow", "");
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": child, "text": "E2E_SLOW_WORK" }),
        )
        .await;
    let slow_running =
        wait_session_working(&c, &child).await && wait_log_contains(&c, &child, "working").await;
    goal_stub::clear_for(&sandbox, &child, "slow");
    let turns_before_int = turn_count(&c, &child).await;
    let int_msg = refusal_line(
        &mcp.call(
            "message_agent",
            json!({
                "session_id": child,
                "text": "E2E_INTERRUPTED_NEXT",
                "delivery": "interrupt",
            }),
        )
        .await,
    );
    let int_landed = wait_log_contains(&c, &child, "E2E_INTERRUPTED_NEXT").await;
    turns_done(&c, &child, turns_before_int + 2).await;
    wait_idle(&c, &child).await;

    let wake_res = parsed(
        &mcp.call(
            "wake_when",
            json!({ "condition": { "kind": "after", "secs": 1 } }),
        )
        .await,
    );
    let wake_id = text(&wake_res, "/wake/id");
    j.alias(&wake_id, "$WAKE_1");
    let wake_header = format!("[from hyprlayer · wake {wake_id}]");
    let wake_arrived = !wake_id.is_empty() && wait_log_contains(&c, &lead, &wake_header).await;

    goal_stub::control_for(&sandbox, &child, "ask", "");
    let turns_before_perm = turn_count(&c, &child).await;
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": child, "text": "E2E_DO_ASK" }),
        )
        .await;
    let mut perm_req_id = String::new();
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let p = parsed(
            &mcp.call("read_prompt", json!({ "session_id": child }))
                .await,
        );
        if let Some(rid) = p["prompts"].as_array().and_then(|arr| {
            arr.iter()
                .find(|item| item["kind"] == "permission")
                .and_then(|item| item["requestId"].as_str())
                .filter(|s| !s.is_empty())
        }) {
            perm_req_id = rid.to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    goal_stub::clear_for(&sandbox, &child, "ask");
    let ans_perm = refusal_line(
        &mcp.call(
            "answer_prompt",
            json!({
                "session_id": child,
                "request_id": perm_req_id,
                "allow": true,
            }),
        )
        .await,
    );
    turns_done(&c, &child, turns_before_perm + 1).await;
    wait_idle(&c, &child).await;

    goal_stub::control_for(&sandbox, &child, "ask-question", "");
    let turns_before_askq = turn_count(&c, &child).await;
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": child, "text": "E2E_DO_QUESTION" }),
        )
        .await;
    let mut q_req_id = String::new();
    let mut q_text = String::new();
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let p = parsed(
            &mcp.call("read_prompt", json!({ "session_id": child }))
                .await,
        );
        if let Some(item) = p["prompts"]
            .as_array()
            .and_then(|arr| arr.iter().find(|item| item["kind"] == "question"))
            && let Some(rid) = item["requestId"].as_str().filter(|s| !s.is_empty())
        {
            q_req_id = rid.to_string();
            q_text = item
                .pointer("/questions/0/question")
                .and_then(Value::as_str)
                .unwrap_or("Ship it?")
                .to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    goal_stub::clear_for(&sandbox, &child, "ask-question");
    let ans_q = refusal_line(
        &mcp.call(
            "answer_question",
            json!({
                "session_id": child,
                "request_id": q_req_id,
                "answers": { q_text: "Yes" },
            }),
        )
        .await,
    );
    turns_done(&c, &child, turns_before_askq + 1).await;
    wait_idle(&c, &child).await;

    goal_stub::control_for(&sandbox, &child, "slow", "");
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": child, "text": "E2E_TO_STOP" }),
        )
        .await;
    let to_stop_working = wait_session_working(&c, &child).await
        && wait_log_contains(&c, &child, "E2E_TO_STOP").await;
    goal_stub::clear_for(&sandbox, &child, "slow");
    let stop_ok = refusal_line(&mcp.call("stop_agent", json!({ "session_id": child })).await);
    wait_idle(&c, &child).await;

    let kill_ok = refusal_line(&mcp.call("kill_agent", json!({ "session_id": child })).await);
    stopped(&c, &child).await;
    let killed_stopped = !live(&c, &child).await;

    let turns_before_resume = turn_count(&c, &child).await;
    let resume_msg = refusal_line(
        &mcp.call(
            "message_agent",
            json!({ "session_id": child, "text": "E2E_RESUMED_AFTER_STOP" }),
        )
        .await,
    );
    turns_done(&c, &child, turns_before_resume + 1).await;
    wait_idle(&c, &child).await;
    let resumed_ok =
        live(&c, &child).await && wait_log_contains(&c, &child, "E2E_RESUMED_AFTER_STOP").await;

    let archive_ok = refusal_line(
        &mcp.call("archive_agent", json!({ "session_id": child }))
            .await,
    );
    stopped(&c, &child).await;
    let archived_row = c
        .list_sessions(ws_life.0.clone())
        .await
        .expect("list_sessions")
        .into_iter()
        .any(|s| s.id == child && s.archived_at.is_some());

    let life_evidence = json!({
        "readOk": read_ok,
        "queuedMsg": q_msg,
        "queuedLanded": queued_landed,
        "slowRunning": slow_running,
        "interruptMsg": int_msg,
        "interruptLanded": int_landed,
        "wakeArrived": wake_arrived,
        "permFound": !perm_req_id.is_empty(),
        "answerPrompt": ans_perm,
        "questionFound": !q_req_id.is_empty(),
        "answerQuestion": ans_q,
        "toStopWorking": to_stop_working,
        "stopOk": stop_ok,
        "killOk": kill_ok,
        "killedStopped": killed_stopped,
        "resumeMsg": resume_msg,
        "resumedOk": resumed_ok,
        "archiveOk": archive_ok,
        "archivedRow": archived_row,
        "endedNotLive": !live(&c, &child).await,
    });
    j.guard(
        "Antigravity Lead reads, messages (queued and interrupt), wakes on timer, reads and answers permission & question prompts, stops, kills, resumes, and archives a child",
        life_evidence
            == json!({
                "readOk": true,
                "queuedMsg": "ok",
                "queuedLanded": true,
                "slowRunning": true,
                "interruptMsg": "ok",
                "interruptLanded": true,
                "wakeArrived": true,
                "permFound": true,
                "answerPrompt": "ok",
                "questionFound": true,
                "answerQuestion": "ok",
                "toStopWorking": true,
                "stopOk": "ok",
                "killOk": "ok",
                "killedStopped": true,
                "resumeMsg": "ok",
                "resumedOk": true,
                "archiveOk": "ok",
                "archivedRow": true,
                "endedNotLive": true,
            }),
        life_evidence,
    );

    j.step(
        "queue lifecycle, commit_workstream, pr_status, merge_line_join, and archive_workstream",
    );
    let added = parsed(
        &mcp.call(
            "queue_add",
            json!({ "title": "Ship feature", "summary": "Add feature and merge" }),
        )
        .await,
    );
    let q_item_id = text(&added, "/id");
    j.alias(&q_item_id, "$Q_ITEM");
    let q_listed = parsed(&mcp.call("queue_list", json!({})).await);
    let q_has_item = q_listed
        .as_array()
        .is_some_and(|items| items.iter().any(|it| it["id"] == json!(q_item_id)));

    let ws_ship = create_ws(&mut mcp, "ship-me").await;
    j.alias(&ws_ship.0, "$WS_SHIP");
    let q_started = refusal_line(
        &mcp.call(
            "queue_start",
            json!({ "id": q_item_id, "workstream_id": ws_ship.0 }),
        )
        .await,
    );

    std::fs::write(ws_ship.1.join("feature.txt"), "shipped\n").expect("write feature.txt");
    let main_head = sandbox.git(&repo, &["rev-parse", "HEAD"]);
    let committed = refusal_line(
        &mcp.call(
            "commit_workstream",
            json!({
                "workstream_id": ws_ship.0,
                "message": "feat: ship\n\nCo-Authored-By: Bot <bot@example.com>",
                "paths": ["feature.txt"],
            }),
        )
        .await,
    );
    let commit_msg = sandbox
        .git(&ws_ship.1, &["log", "-1", "--format=%B"])
        .trim()
        .to_string();
    let main_unchanged = sandbox.git(&repo, &["rev-parse", "HEAD"]) == main_head;

    let ws_branch = sandbox
        .git(&ws_ship.1, &["branch", "--show-current"])
        .trim()
        .to_string();
    sandbox.git(
        &ws_ship.1,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("HEAD:refs/heads/{ws_branch}"),
        ],
    );
    let ws_branch_static: &'static str = Box::leak(ws_branch.into_boxed_str());
    open_pr(
        &gh_state,
        ws_branch_static,
        FakePr {
            merge_state: "CLEAN",
            ..FakePr::new(7, "OPEN")
        },
    );
    let pr_res = parsed(
        &mcp.call("pr_status", json!({ "workstream_id": ws_ship.0 }))
            .await,
    );
    let pr_found = pr_res["kind"] == json!("found") && pr_res["pr"]["number"] == json!(7);
    let joined = refusal_line(
        &mcp.call("merge_line_join", json!({ "workstream_id": ws_ship.0 }))
            .await,
    );
    let merged_kind = wait_merge_kind(&c, &project, &ws_ship.0, "merged").await;
    let gh_merges = fake_gh::merges(&gh_state);

    let q_done = refusal_line(&mcp.call("queue_done", json!({ "id": q_item_id })).await);
    let q_after = parsed(&mcp.call("queue_list", json!({})).await);
    let q_empty_after = q_after.as_array().is_some_and(Vec::is_empty);

    let ws_arch = create_ws(&mut mcp, "to-archive").await;
    j.alias(&ws_arch.0, "$WS_ARCH");
    let ws_archived = refusal_line(
        &mcp.call("archive_workstream", json!({ "workstream_id": ws_arch.0 }))
            .await,
    );
    let ws_list_after = parsed(&mcp.call("list_workstreams", json!({})).await);
    let ws_arch_gone = !ws_list_after
        .as_array()
        .is_some_and(|items| items.iter().any(|w| w["id"] == json!(ws_arch.0)));

    let workflow_evidence = json!({
        "qHasItem": q_has_item,
        "qStarted": q_started,
        "committed": committed,
        "commitMsg": commit_msg,
        "mainUnchanged": main_unchanged,
        "prFound": pr_found,
        "joined": joined,
        "mergedKind": merged_kind,
        "ghMerges": gh_merges,
        "qDone": q_done,
        "qEmptyAfter": q_empty_after,
        "wsArchived": ws_archived,
        "wsArchGone": ws_arch_gone,
    });
    j.guard(
        "queue, commit_workstream (stripping trailer), pr_status, merge_line_join, and archive_workstream all work end-to-end",
        workflow_evidence
            == json!({
                "qHasItem": true,
                "qStarted": "ok",
                "committed": "ok",
                "commitMsg": "feat: ship",
                "mainUnchanged": true,
                "prFound": true,
                "joined": "ok",
                "mergedKind": "merged",
                "ghMerges": ["#7 --squash main"],
                "qDone": "ok",
                "qEmptyAfter": true,
                "wsArchived": "ok",
                "wsArchGone": true,
            }),
        workflow_evidence,
    );

    j.step("child reports arrive once before restart, across server restart, and after Clear");
    let ws_rep = create_ws(&mut mcp, "reports").await;
    j.alias(&ws_rep.0, "$WS_REP");
    let rep_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "E2E_REPORT_1",
                "title": "reporter",
                "harness": "claude",
                "workstream_id": ws_rep.0,
            }),
        )
        .await;
    let rep_child = text(&parsed(&rep_spawn), "/sessionId");
    j.alias(&rep_child, "$REP_CHILD");
    turns_done(&c, &rep_child, 1).await;
    let rep1_arrived = wait_finish_notices(&c, &lead, &rep_child, 1).await;
    tokio::time::sleep(QUIET).await;
    let rep1_count = finish_notice_count(&c, &lead, &rep_child).await;

    let token_before_restart =
        env_var(&agent_env(&sandbox, &lead), "HYPRLAYER_AGENT_TOKEN").to_string();
    drop(mcp);
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    announce_targeted(&c).await;
    let (_, _, _, lead_resumed_ev) = c
        .resume_session_stream(lead.clone(), None, None, None, None)
        .await
        .expect("resume Lead after restart");
    drop(lead_resumed_ev);
    let mut mcp = lead_mcp_after(
        &mut j,
        &sandbox,
        &lead,
        "$AGY_TOKEN_2",
        &token_before_restart,
    )
    .await;

    let turns_before_rep2 = turn_count(&c, &rep_child).await;
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": rep_child, "text": "E2E_REPORT_2" }),
        )
        .await;
    turns_done(&c, &rep_child, turns_before_rep2 + 1).await;
    let rep2_arrived = wait_finish_notices(&c, &lead, &rep_child, 2).await;
    tokio::time::sleep(QUIET).await;
    let rep2_count = finish_notice_count(&c, &lead, &rep_child).await;

    drop(mcp);
    c.clear_lead(lead.clone()).await.expect("clear_lead");
    stopped(&c, &lead).await;
    let lead2 = message_lead(&mut j, &c, &project, "E2E_AFTER_CLEAR")
        .await
        .expect("fresh Antigravity Lead after Clear");
    j.alias(&lead2, "$AGY_LEAD_CLEAR");
    turns_done(&c, &lead2, 1).await;
    let mut mcp = lead_mcp(&mut j, &sandbox, &lead2, "$AGY_TOKEN_3").await;

    let turns_before_rep3 = turn_count(&c, &rep_child).await;
    let _ = mcp
        .call(
            "message_agent",
            json!({ "session_id": rep_child, "text": "E2E_REPORT_3" }),
        )
        .await;
    turns_done(&c, &rep_child, turns_before_rep3 + 1).await;
    let rep3_arrived = wait_finish_notices(&c, &lead2, &rep_child, 1).await;
    tokio::time::sleep(QUIET).await;
    let rep3_count_new = finish_notice_count(&c, &lead2, &rep_child).await;
    let rep3_count_cleared = finish_notice_count(&c, &lead, &rep_child).await;

    let report_evidence = json!({
        "rep1Arrived": rep1_arrived,
        "rep1Count": rep1_count,
        "rep2Arrived": rep2_arrived,
        "rep2Count": rep2_count,
        "rep3Arrived": rep3_arrived,
        "rep3CountNew": rep3_count_new,
        "rep3CountCleared": rep3_count_cleared,
    });
    j.guard(
        "each child turn report arrives once before restart, across restart, and to the new Lead after Clear without reaching the cleared Lead",
        report_evidence
            == json!({
                "rep1Arrived": true,
                "rep1Count": 1,
                "rep2Arrived": true,
                "rep2Count": 2,
                "rep3Arrived": true,
                "rep3CountNew": 1,
                "rep3CountCleared": 2,
            }),
        report_evidence,
    );

    j.step("Antigravity Lead write and spawn refusals match Claude");
    let lead2_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let guard_hook = lead_guard_from_launch(&lead2_launch).expect("lead2 guard hook");
    let guard_env = in_sandbox_home(agent_env(&sandbox, &lead2), &sandbox);
    let harness = GuardHarness {
        command: guard_hook.command,
        agents_dir: guard_hook.agents_dir,
        env: guard_env,
    };

    let main_write = eval_guard_hook(
        &harness,
        build_guard_payload(
            "write_file",
            json!({ "Path": repo.join("README.md"), "Content": "no" }),
            &repo,
            None,
        ),
    )
    .await
    .decision;

    let ws_ref = create_ws(&mut mcp, "refusal-owned").await;
    j.alias(&ws_ref.0, "$WS_REF");
    let owned_before_spawn = eval_guard_hook(
        &harness,
        build_guard_payload(
            "write_file",
            json!({ "Path": ws_ref.1.join("a.txt"), "Content": "ok" }),
            &repo,
            None,
        ),
    )
    .await
    .decision;
    let delegated_spawn = mcp
        .call(
            "spawn_agent",
            json!({
                "prompt": "E2E_DELEGATE_TAKEOVER",
                "title": "delegate",
                "harness": "claude",
                "workstream_id": ws_ref.0,
            }),
        )
        .await;
    let delegate_id = text(&parsed(&delegated_spawn), "/sessionId");
    j.alias(&delegate_id, "$DELEGATE_CHILD");
    turns_done(&c, &delegate_id, 1).await;
    let owned_after_spawn = eval_guard_hook(
        &harness,
        build_guard_payload(
            "write_file",
            json!({ "Path": ws_ref.1.join("b.txt"), "Content": "no" }),
            &repo,
            None,
        ),
    )
    .await
    .decision;

    let ws_ref_arch = create_ws(&mut mcp, "refusal-archived").await;
    j.alias(&ws_ref_arch.0, "$WS_REF_ARCH");
    let owned_before_archive = eval_guard_hook(
        &harness,
        build_guard_payload(
            "write_file",
            json!({ "Path": ws_ref_arch.1.join("a.txt"), "Content": "ok" }),
            &repo,
            None,
        ),
    )
    .await
    .decision;
    let _ = mcp
        .call(
            "archive_workstream",
            json!({ "workstream_id": ws_ref_arch.0 }),
        )
        .await;
    let owned_after_archive = eval_guard_hook(
        &harness,
        build_guard_payload(
            "write_file",
            json!({ "Path": ws_ref_arch.1.join("b.txt"), "Content": "no" }),
            &repo,
            None,
        ),
    )
    .await
    .decision;

    let who = parsed(&mcp.call("whoami", json!({})).await);
    let own_ws_id = text(&who, "/workstreamId");
    let spawn_omitted_ws = refusal_line(
        &mcp.call(
            "spawn_agent",
            json!({ "prompt": "E2E_NO_WS", "harness": "claude" }),
        )
        .await,
    );
    let spawn_own_ws = refusal_line(
        &mcp.call(
            "spawn_agent",
            json!({
                "prompt": "E2E_OWN_WS",
                "harness": "claude",
                "workstream_id": own_ws_id,
            }),
        )
        .await,
    );

    let refusal_evidence = json!({
        "mainWrite": main_write,
        "ownedBeforeSpawn": owned_before_spawn,
        "ownedAfterSpawn": owned_after_spawn,
        "ownedBeforeArchive": owned_before_archive,
        "ownedAfterArchive": owned_after_archive,
        "spawnOmittedDenied": spawn_omitted_ws.starts_with("agent_control_denied:"),
        "spawnOwnWsDenied": spawn_own_ws.starts_with("agent_control_denied:"),
    });
    j.guard(
        "main checkout, delegated worktree, archived worktree, omitted workstream_id, and Lead's own workstream_id are all refused",
        refusal_evidence
            == json!({
                "mainWrite": "deny",
                "ownedBeforeSpawn": "allow",
                "ownedAfterSpawn": "deny",
                "ownedBeforeArchive": "allow",
                "ownedAfterArchive": "deny",
                "spawnOmittedDenied": true,
                "spawnOwnWsDenied": true,
            }),
        refusal_evidence,
    );

    j.step(
        "four children finish during one Antigravity Lead turn: all four reports appear once in order, and a person's send is never refused by agent turns while another device's stale send is refused",
    );
    let desktop_a = server.connect().await;
    desktop_a
        .announce_client(
            "desktop-a".into(),
            "device-a".into(),
            TARGETED_EVENTS.map(str::to_string).to_vec(),
        )
        .await
        .expect("announce desktop-a");
    let desktop_b = server.connect().await;
    desktop_b
        .announce_client(
            "desktop-b".into(),
            "device-b".into(),
            TARGETED_EVENTS.map(str::to_string).to_vec(),
        )
        .await
        .expect("announce desktop-b");

    let mut burst_ws = Vec::new();
    for i in 1..=4 {
        let ws = create_ws(&mut mcp, &format!("burst-{i}")).await;
        j.alias(&ws.0, format!("$WS_BURST_{i}"));
        burst_ws.push(ws.0);
    }

    wait_idle(&c, &lead2).await;
    let (_, _, _, mut lead2_events) = desktop_a
        .resume_session_stream(lead2.clone(), None, None, None, None)
        .await
        .expect("attach desktop-a to lead2");
    let log_len_before_burst = c
        .get_session_log(lead2.clone())
        .await
        .expect("get_session_log")
        .len();
    let _ = j
        .call(
            &desktop_a,
            Request::SendUserMessage {
                session_id: lead2.clone(),
                text: "E2E_WRITING".into(),
                attached_docs: vec![],
                prompt_name: None,
                client_message_id: Some("cmid-burst-writing".into()),
                base_rev: None,
            },
        )
        .await
        .expect("desktop-a starts E2E_WRITING on lead2");
    let _ = recv_until(
        &mut lead2_events,
        |e| matches!(e, SessionEvent::PartialText { text, .. } if text.contains("One, tw")),
    )
    .await;
    let rev_before_notices = desktop_a
        .list_session_turns(lead2.clone(), LogCursor::Tail, 1)
        .await
        .expect("list_session_turns before notices")
        .rev;

    for (idx, ws_id) in burst_ws.iter().enumerate() {
        let n = idx + 1;
        let spawned = mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": format!("E2E_BURST_{n}"),
                    "title": format!("BURST_REPORT_{n}"),
                    "harness": "claude",
                    "workstream_id": ws_id,
                }),
            )
            .await;
        let cid = text(&parsed(&spawned), "/sessionId");
        j.alias(&cid, format!("$BURST_CHILD_{n}"));
        turns_done(&c, &cid, 1).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    agy_stub::release_writing(&sandbox);

    let burst_labels = [
        "BURST_REPORT_1",
        "BURST_REPORT_2",
        "BURST_REPORT_3",
        "BURST_REPORT_4",
    ];
    let burst_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let log = c
            .get_session_log(lead2.clone())
            .await
            .expect("get_session_log");
        let after_burst = &log[log_len_before_burst..];
        let all_seen = burst_labels.iter().all(|label| {
            after_burst.iter().any(|row| {
                matches!(&row.event, SessionEvent::UserMessage { text, .. } if text.contains(label))
            })
        });
        let working = c
            .list_active_sessions()
            .await
            .expect("list_active_sessions")
            .into_iter()
            .any(|a| a.session.id == lead2 && a.session.working);
        if (all_seen && !working) || tokio::time::Instant::now() >= burst_deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(QUIET).await;

    let log = c
        .get_session_log(lead2.clone())
        .await
        .expect("get_session_log");
    let after_burst = &log[log_len_before_burst..];
    let log_counts: Vec<usize> = burst_labels
        .iter()
        .map(|label| {
            after_burst
                .iter()
                .filter(|row| {
                    matches!(
                        &row.event,
                        SessionEvent::UserMessage { text, .. } if text.contains(label)
                    )
                })
                .count()
        })
        .collect();
    let log_order: Vec<&str> = after_burst
        .iter()
        .filter_map(|row| match &row.event {
            SessionEvent::UserMessage { text, .. } => burst_labels
                .iter()
                .copied()
                .find(|label| text.contains(label)),
            _ => None,
        })
        .collect();
    let taken = agy_stub::taken_prompts(&sandbox);
    let taken_counts: Vec<usize> = burst_labels
        .iter()
        .map(|label| taken.iter().filter(|p| p.contains(label)).count())
        .collect();
    let taken_order: Vec<&str> = taken
        .iter()
        .filter_map(|p| burst_labels.iter().copied().find(|label| p.contains(label)))
        .collect();
    let mut spurious_turn_dones = 0usize;
    let mut saw_turn_content = false;
    for row in after_burst {
        match &row.event {
            SessionEvent::UserMessage { .. } | SessionEvent::AssistantText { .. } => {
                saw_turn_content = true;
            }
            SessionEvent::TurnDone { .. } => {
                if !saw_turn_content {
                    spurious_turn_dones += 1;
                }
                saw_turn_content = false;
            }
            _ => {}
        }
    }

    let turns_before_person_after = turn_count(&c, &lead2).await;
    let person_after_notices = j
        .call(
            &desktop_a,
            Request::SendUserMessage {
                session_id: lead2.clone(),
                text: "E2E_PERSON_AFTER_NOTICES".into(),
                attached_docs: vec![],
                prompt_name: None,
                client_message_id: Some("cmid-person-after".into()),
                base_rev: Some(rev_before_notices),
            },
        )
        .await;
    let person_after_code = person_after_notices.as_ref().err().map(|e| e.code.clone());
    if person_after_notices.is_ok() {
        turns_done(&c, &lead2, turns_before_person_after + 1).await;
    }
    wait_idle(&c, &lead2).await;

    while tokio::time::timeout(Duration::from_millis(20), lead2_events.recv())
        .await
        .is_ok()
    {}
    let _ = j
        .call(
            &desktop_a,
            Request::SendUserMessage {
                session_id: lead2.clone(),
                text: "E2E_WRITING".into(),
                attached_docs: vec![],
                prompt_name: None,
                client_message_id: Some("cmid-inflight-writing".into()),
                base_rev: None,
            },
        )
        .await
        .expect("desktop-a starts second E2E_WRITING on lead2");
    let _ = recv_until(
        &mut lead2_events,
        |e| matches!(e, SessionEvent::PartialText { text, .. } if text.contains("One, tw")),
    )
    .await;
    let rev_during_writing = desktop_a
        .list_session_turns(lead2.clone(), LogCursor::Tail, 1)
        .await
        .expect("list_session_turns during writing")
        .rev;
    let agent_inflight_reply = mcp
        .call(
            "message_agent",
            json!({
                "session_id": lead2,
                "text": "AGENT_IN_FLIGHT_PING",
            }),
        )
        .await;
    let agent_inflight_sent = !tool_failed(&agent_inflight_reply);
    let person_during_agent = j
        .call(
            &desktop_a,
            Request::SendUserMessage {
                session_id: lead2.clone(),
                text: "E2E_PERSON_DURING_AGENT".into(),
                attached_docs: vec![],
                prompt_name: None,
                client_message_id: Some("cmid-person-during-agent".into()),
                base_rev: Some(rev_during_writing),
            },
        )
        .await;
    let person_during_agent_code = person_during_agent.as_ref().err().map(|e| e.code.clone());
    agy_stub::release_writing(&sandbox);
    if person_during_agent.is_ok() {
        let inflight_deadline = tokio::time::Instant::now() + IO;
        while tokio::time::Instant::now() < inflight_deadline {
            let log = c
                .get_session_log(lead2.clone())
                .await
                .expect("get_session_log");
            let seen = log.iter().any(|row| {
                matches!(
                    &row.event,
                    SessionEvent::UserMessage {
                        client_message_id: Some(id),
                        ..
                    } if id == "cmid-person-during-agent"
                )
            });
            let working = c
                .list_active_sessions()
                .await
                .expect("list_active_sessions")
                .into_iter()
                .any(|a| a.session.id == lead2 && a.session.working);
            if seen && !working {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    } else {
        wait_idle(&c, &lead2).await;
    }
    drop(lead2_events);

    let other_device_stale = j
        .call(
            &desktop_b,
            Request::SendUserMessage {
                session_id: lead2.clone(),
                text: "E2E_OTHER_DEVICE_STALE".into(),
                attached_docs: vec![],
                prompt_name: None,
                client_message_id: Some("cmid-other-device-stale".into()),
                base_rev: Some(rev_before_notices),
            },
        )
        .await;
    let other_device_code = other_device_stale.as_ref().err().map(|e| e.code.clone());

    let burst_evidence = json!({
        "logCounts": log_counts,
        "takenCounts": taken_counts,
        "takenMatchesLogOrder": taken_order.len() == 4 && taken_order == log_order,
        "spuriousTurnDones": spurious_turn_dones,
        "personAfterNotices": person_after_code,
        "agentInFlightSent": agent_inflight_sent,
        "personDuringAgent": person_during_agent_code,
        "otherDeviceStale": other_device_code,
    });
    j.guard(
        "all four child reports land once in order with no spurious TurnDones, person sends succeed across agent turns and in-flight agent sends, and another device behind them is refused with stale_transcript",
        burst_evidence
            == json!({
                "logCounts": [1, 1, 1, 1],
                "takenCounts": [1, 1, 1, 1],
                "takenMatchesLogOrder": true,
                "spuriousTurnDones": 0,
                "personAfterNotices": Value::Null,
                "agentInFlightSent": true,
                "personDuringAgent": Value::Null,
                "otherDeviceStale": "stale_transcript",
            }),
        burst_evidence,
    );

    drop(mcp);
    server.shutdown(&c).await;
    j.finish();
}

const PTY_AGY_166: &str = r#"#!/bin/sh
case "$1" in --version) printf '1.6.6\n'; exit 0 ;; esac
dir="$(dirname "$0")/../agent-control/${HYPRLAYER_TERMINAL_ID:-agy}"
mkdir -p "$dir"
for a in "$@"; do printf '%s\n' "$a"; done > "$dir/argv.part"
env | grep -E '^HYPRLAYER_' > "$dir/env.part"
mv -f "$dir/argv.part" "$dir/argv"
mv -f "$dir/env.part" "$dir/env"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/stdin.log"
done
"#;

const PTY_AGY_167: &str = r#"#!/bin/sh
case "$1" in --version) printf '1.6.7\n'; exit 0 ;; esac
dir="$(dirname "$0")/../agent-control/${HYPRLAYER_TERMINAL_ID:-agy}"
mkdir -p "$dir"
for a in "$@"; do printf '%s\n' "$a"; done > "$dir/argv.part"
env | grep -E '^HYPRLAYER_' > "$dir/env.part"
mv -f "$dir/argv.part" "$dir/argv"
mv -f "$dir/env.part" "$dir/env"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/stdin.log"
done
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_hooks_and_delegates() {
    let mut sandbox = Sandbox::new();
    sandbox.set_env("USERPROFILE", sandbox.home.clone());
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    agy_stub::set_version(&sandbox, "1.6.7");
    let pty_agy_166 = install(&sandbox, "pty-agy-166", PTY_AGY_166);
    let pty_agy_167 = install(&sandbox, "pty-agy-167", PTY_AGY_167);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("antigravity_hooks_and_delegates", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    announce_targeted(&c).await;

    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    update_settings(&mut j, &c, |s| {
        s.tab_titles.enabled = false;
    })
    .await;
    let ws_view = create_workstream(&mut j, &c, &project, "HooksAndDelegates").await;
    let ws_id = text(&ws_view, "/item/id");
    j.alias(&ws_id, "$WS");

    j.step("antigravity PTY hooks gate PreToolUse at agy >= 1.6.7");
    set_engine(&mut j, &c, "antigravity", &pty_agy_166, &[]).await;
    let (launched_166, _stream_166) = launch_pty(&c, &ws_id, "antigravity").await;
    j.alias(&launched_166.terminal_id, "$PTY_166");
    let env_166_ready = appears(&launch_log(&sandbox, &launched_166.terminal_id).join("env")).await;
    let hooks_166_path = sandbox
        .app_data
        .join("agent-control")
        .join("launch")
        .join(&launched_166.terminal_id)
        .join("agy")
        .join(".agents")
        .join("hooks.json");
    let hooks_166 = sandbox.read_json(&hooks_166_path);
    let old_has_core_events = ["SessionStart", "PreInvocation", "PostToolUse", "Stop"]
        .iter()
        .all(|ev| hooks_166.pointer(&format!("/hyprlayer/{ev}")).is_some());
    let old_omits_pretool = hooks_166.pointer("/hyprlayer/PreToolUse").is_none();

    set_engine(&mut j, &c, "antigravity", &pty_agy_167, &[]).await;
    let (launched_167, _stream_167) = launch_pty(&c, &ws_id, "antigravity").await;
    j.alias(&launched_167.terminal_id, "$PTY_167");
    let env_167_ready = appears(&launch_log(&sandbox, &launched_167.terminal_id).join("env")).await;
    let hooks_167_path = sandbox
        .app_data
        .join("agent-control")
        .join("launch")
        .join(&launched_167.terminal_id)
        .join("agy")
        .join(".agents")
        .join("hooks.json");
    let hooks_167 = sandbox.read_json(&hooks_167_path);
    let new_has_hyprlayer_key = hooks_167.as_object().is_some_and(|obj| {
        obj.contains_key("hyprlayer") && !obj.contains_key("~~~hyprlayer-lead-guard")
    });
    let new_has_all_five = [
        "SessionStart",
        "PreInvocation",
        "PreToolUse",
        "PostToolUse",
        "Stop",
    ]
    .iter()
    .all(|ev| hooks_167.pointer(&format!("/hyprlayer/{ev}")).is_some());
    let new_pretool_matcher_star = hooks_167
        .pointer("/hyprlayer/PreToolUse/0/matcher")
        .and_then(Value::as_str)
        == Some("*");

    let gating_evidence = json!({
        "env166Ready": env_166_ready,
        "oldHasCoreEvents": old_has_core_events,
        "oldOmitsPretool": old_omits_pretool,
        "env167Ready": env_167_ready,
        "newHasHyprlayerKey": new_has_hyprlayer_key,
        "newHasAllFive": new_has_all_five,
        "newPretoolMatcherStar": new_pretool_matcher_star,
    });
    j.guard(
        "1.6.6 omits PreToolUse while 1.6.7 writes hyprlayer PreToolUse with matcher * alongside the 4 lifecycle events",
        gating_evidence
            == json!({
                "env166Ready": true,
                "oldHasCoreEvents": true,
                "oldOmitsPretool": true,
                "env167Ready": true,
                "newHasHyprlayerKey": true,
                "newHasAllFive": true,
                "newPretoolMatcherStar": true,
            }),
        gating_evidence,
    );

    j.step("PreToolUse hook prints {} and updates live PTY action and AskUserQuestion state");
    let pty_env = agent_env(&sandbox, &launched_167.terminal_id);
    let (cmd_code, cmd_stdout, _) = run_agy_hook(
        "PreToolUse",
        json!({
            "hookEventName": "PreToolUse",
            "conversationId": "agy-pretool-167",
            "toolCall": {
                "name": "run_command",
                "args": { "CommandLine": "cargo test" },
            },
        }),
        &pty_env,
    )
    .await;
    let cmd_seen = wait_pty_agent(&c, &ws_id, &launched_167.terminal_id, |a| {
        a.state == PtyAgentState::Working
            && a.activity
                .as_deref()
                .is_some_and(|s| s.contains("run_command") && s.contains("cargo test"))
            && a.actions.as_ref().is_some_and(|acts| {
                acts.iter()
                    .any(|act| act.kind == ActionKind::Command && act.count >= 1)
            })
    })
    .await;

    let (ask_code, ask_stdout, _) = run_agy_hook(
        "PreToolUse",
        json!({
            "hookEventName": "PreToolUse",
            "conversationId": "agy-pretool-167",
            "toolCall": {
                "name": "ask_question",
                "args": { "question": "Proceed?" },
            },
        }),
        &pty_env,
    )
    .await;
    let ask_seen = wait_pty_agent(&c, &ws_id, &launched_167.terminal_id, |a| {
        a.state == PtyAgentState::AwaitingQuestion
    })
    .await;

    let _ = c.kill_pty_agent(launched_166.terminal_id.clone()).await;
    let _ = c.kill_pty_agent(launched_167.terminal_id.clone()).await;

    let pretool_evidence = json!({
        "cmdExit": cmd_code,
        "cmdStdout": cmd_stdout,
        "cmdSeen": cmd_seen,
        "askExit": ask_code,
        "askStdout": ask_stdout,
        "askSeen": ask_seen,
    });
    j.guard(
        "PreToolUse prints {} and reports live command activity/actions and AwaitingQuestion state before PostToolUse",
        pretool_evidence
            == json!({
                "cmdExit": 0,
                "cmdStdout": "{}",
                "cmdSeen": true,
                "askExit": 0,
                "askStdout": "{}",
                "askSeen": true,
            }),
        pretool_evidence,
    );

    j.step("PreToolUse hook does not stall when server socket is absent or unresponsive");
    let down_env = vec![
        (
            "HYPRLAYER_SOCKET".to_string(),
            sandbox
                .root
                .join("missing-server.sock")
                .to_string_lossy()
                .into_owned(),
        ),
        ("HYPRLAYER_AGENT_TOKEN".to_string(), "bogus-token".into()),
    ];
    let (down_code, down_stdout, down_elapsed) = run_agy_hook(
        "PreToolUse",
        json!({
            "hookEventName": "PreToolUse",
            "conversationId": "agy-down",
            "toolCall": {
                "name": "run_command",
                "args": { "CommandLine": "echo hi" },
            },
        }),
        &down_env,
    )
    .await;
    let down_fast = down_elapsed < Duration::from_secs(2);

    #[cfg(unix)]
    let (slow_code, slow_stdout, slow_bounded) = {
        let slow_sock = sandbox.root.join("slow.sock");
        let _ = std::fs::remove_file(&slow_sock);
        let listener = tokio::net::UnixListener::bind(&slow_sock).expect("bind slow.sock");
        let hold = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let slow_env = vec![
            (
                "HYPRLAYER_SOCKET".to_string(),
                slow_sock.to_string_lossy().into_owned(),
            ),
            ("HYPRLAYER_AGENT_TOKEN".to_string(), "bogus-token".into()),
        ];
        let (code, stdout, elapsed) = run_agy_hook(
            "PreToolUse",
            json!({
                "hookEventName": "PreToolUse",
                "conversationId": "agy-slow",
                "toolCall": {
                    "name": "run_command",
                    "args": { "CommandLine": "echo slow" },
                },
            }),
            &slow_env,
        )
        .await;
        hold.abort();
        let _ = std::fs::remove_file(&slow_sock);
        let bounded =
            elapsed >= Duration::from_millis(400) && elapsed < Duration::from_millis(2500);
        (code, stdout, bounded)
    };
    #[cfg(not(unix))]
    let (slow_code, slow_stdout, slow_bounded) = (0, "{}".to_string(), true);

    let resilience_evidence = json!({
        "downExit": down_code,
        "downStdout": down_stdout,
        "downFast": down_fast,
        "slowExit": slow_code,
        "slowStdout": slow_stdout,
        "slowBounded": slow_bounded,
    });
    j.guard(
        "PreToolUse exits 0 with {} quickly when socket is missing and within REPORT_BUDGET when server hangs",
        resilience_evidence
            == json!({
                "downExit": 0,
                "downStdout": "{}",
                "downFast": true,
                "slowExit": 0,
                "slowStdout": "{}",
                "slowBounded": true,
            }),
        resilience_evidence,
    );

    j.step("Antigravity chat enforces Workshop agent delegate limits through stage-guard");
    let agents_dir = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&agents_dir).expect("create .claude/agents");
    let helper_a = agents_dir.join("helper-a.md");
    let helper_b = agents_dir.join("helper-b.md");
    let delegator = agents_dir.join("delegator.md");
    std::fs::write(
        &helper_a,
        "---\nname: helper-a\ndescription: Helper A\n---\nYou are helper A.\n",
    )
    .expect("write helper-a.md");
    std::fs::write(
        &helper_b,
        "---\nname: helper-b\ndescription: Helper B\n---\nYou are helper B.\n",
    )
    .expect("write helper-b.md");
    std::fs::write(
        &delegator,
        "---\nname: delegator\ndescription: Delegator agent\n---\nYou delegate only to allowed helpers.\n",
    )
    .expect("write delegator.md");
    let helper_a_key = helper_a.to_string_lossy().into_owned();
    let delegator_key = delegator.to_string_lossy().into_owned();

    update_settings(&mut j, &c, {
        let delegator_key = delegator_key.clone();
        let helper_a_key = helper_a_key.clone();
        move |s| {
            s.agents.overlays.insert(
                delegator_key.clone(),
                AgentOverlay {
                    delegates: vec![helper_a_key.clone()],
                    ..AgentOverlay::default()
                },
            );
        }
    })
    .await;

    let (delegator_sess, _, _, mut delegator_ev) = c
        .start_stage_session_stream(
            ws_id.clone(),
            Stage::General,
            "delegate check".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                agent_key: Some(delegator_key),
                ..Default::default()
            },
        )
        .await
        .expect("start delegator antigravity chat");
    j.alias(&delegator_sess.id, "$DELEGATOR_CHAT");
    c.launch_and_converse(delegator_sess.id.clone())
        .await
        .expect("launch delegator chat");
    let _ = recv_until(&mut delegator_ev, is_turn_done).await;
    drop(delegator_ev);

    let agy_launch = agy_stub::launches(&sandbox)
        .pop()
        .expect("delegator agy launch");
    let policy_path = find_agy_policy_path(&agy_launch).expect("delegator policy.json");

    let delegate_verdicts = json!({
        "helperA": run_agy_stage_guard(&policy_path, "invoke_subagent", json!({ "TypeName": "helper-a" })).await,
        "helperB": run_agy_stage_guard(&policy_path, "invoke_subagent", json!({ "TypeName": "helper-b" })).await,
        "self": run_agy_stage_guard(&policy_path, "invoke_subagent", json!({ "TypeName": "self" })).await,
        "defineSubagent": run_agy_stage_guard(&policy_path, "define_subagent", json!({ "Name": "x" })).await,
        "swarm": run_agy_stage_guard(&policy_path, "swarm", json!({ "action": "add" })).await,
    });
    j.guard(
        "stage-guard allows helper-a and denies helper-b, self, define_subagent, and swarm",
        delegate_verdicts
            == json!({
                "helperA": "allow",
                "helperB": "deny",
                "self": "deny",
                "defineSubagent": "deny",
                "swarm": "deny",
            }),
        delegate_verdicts,
    );

    j.step(
        "Workshop agent tool limits and user deny/ask rules override hyprlayer MCP auto-approval",
    );
    let no_spawn_agent = agents_dir.join("no-spawn.md");
    std::fs::write(
        &no_spawn_agent,
        "---\nname: no-spawn\ndescription: Disallows spawn_agent\ndisallowedTools: mcp__hyprlayer__spawn_agent\n---\nYou cannot spawn agents.\n",
    )
    .expect("write no-spawn.md");
    let read_only_agent = agents_dir.join("read-only-agent.md");
    std::fs::write(
        &read_only_agent,
        "---\nname: read-only-agent\ndescription: Read tools only\ntools: Read\n---\nYou may only read.\n",
    )
    .expect("write read-only-agent.md");
    let mcp_rules_agent = agents_dir.join("mcp-rules.md");
    std::fs::write(
        &mcp_rules_agent,
        "---\nname: mcp-rules\ndescription: MCP deny and ask rules\n---\nFollow MCP rules.\n",
    )
    .expect("write mcp-rules.md");
    let no_hl_server_agent = agents_dir.join("no-hl-server.md");
    std::fs::write(
        &no_hl_server_agent,
        "---\nname: no-hl-server\ndescription: Disallows entire hyprlayer MCP server\ndisallowedTools: mcp__hyprlayer\n---\nNo hyprlayer MCP tools.\n",
    )
    .expect("write no-hl-server.md");
    let allow_hl_server_agent = agents_dir.join("allow-hl-server.md");
    std::fs::write(
        &allow_hl_server_agent,
        "---\nname: allow-hl-server\ndescription: Allows Read and hyprlayer MCP server\ntools: Read, mcp__hyprlayer\n---\nRead and hyprlayer MCP tools only.\n",
    )
    .expect("write allow-hl-server.md");
    let deny_hl_rule_agent = agents_dir.join("deny-hl-server-rule.md");
    std::fs::write(
        &deny_hl_rule_agent,
        "---\nname: deny-hl-server-rule\ndescription: Overlay deny rule on plain mcp__hyprlayer\n---\nFollow server deny rule.\n",
    )
    .expect("write deny-hl-server-rule.md");
    let no_spawn_key = no_spawn_agent.to_string_lossy().into_owned();
    let read_only_key = read_only_agent.to_string_lossy().into_owned();
    let mcp_rules_key = mcp_rules_agent.to_string_lossy().into_owned();
    let no_hl_server_key = no_hl_server_agent.to_string_lossy().into_owned();
    let allow_hl_server_key = allow_hl_server_agent.to_string_lossy().into_owned();
    let deny_hl_rule_key = deny_hl_rule_agent.to_string_lossy().into_owned();

    update_settings(&mut j, &c, {
        let mcp_rules_key = mcp_rules_key.clone();
        let deny_hl_rule_key = deny_hl_rule_key.clone();
        move |s| {
            s.agents.overlays.insert(
                mcp_rules_key.clone(),
                AgentOverlay {
                    rules: vec![
                        AgentRule {
                            id: "deny-create-ws".into(),
                            action: AgentRuleAction::Deny,
                            pattern: "mcp__hyprlayer__create_workstream".into(),
                        },
                        AgentRule {
                            id: "ask-message-agent".into(),
                            action: AgentRuleAction::Ask,
                            pattern: "mcp__hyprlayer__message_agent".into(),
                        },
                    ],
                    ..AgentOverlay::default()
                },
            );
            s.agents.overlays.insert(
                deny_hl_rule_key.clone(),
                AgentOverlay {
                    rules: vec![AgentRule {
                        id: "deny-hl-server".into(),
                        action: AgentRuleAction::Deny,
                        pattern: "mcp__hyprlayer".into(),
                    }],
                    ..AgentOverlay::default()
                },
            );
        }
    })
    .await;

    let (no_spawn_sess, _, _, mut no_spawn_ev) = c
        .start_stage_session_stream(
            ws_id.clone(),
            Stage::General,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Auto),
                agent_key: Some(no_spawn_key),
                ..Default::default()
            },
        )
        .await
        .expect("start no-spawn chat");
    j.alias(&no_spawn_sess.id, "$NO_SPAWN_CHAT");
    c.launch_and_converse(no_spawn_sess.id.clone())
        .await
        .expect("launch no-spawn chat");
    let _ = recv_until(&mut no_spawn_ev, is_turn_done).await;
    let no_spawn_policy =
        find_agy_policy_path(&agy_stub::launches(&sandbox).pop().expect("no-spawn launch"))
            .expect("no-spawn policy.json");
    let no_spawn_verdicts = json!({
        "hookSpawnPrefixed": run_agy_stage_guard(&no_spawn_policy, "mcp__hyprlayer__spawn_agent", json!({})).await,
        "hookSpawnCall": run_agy_stage_guard(&no_spawn_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer", "ToolName": "spawn_agent", "Arguments": {} })).await,
        "hookMessageCall": run_agy_stage_guard(&no_spawn_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer", "ToolName": "message_agent", "Arguments": {} })).await,
        "chatSpawnPrefixed": run_mcp_probe(&c, &no_spawn_sess.id, &mut no_spawn_ev, "mcp__hyprlayer__spawn_agent {}", "ns-spawn-p").await,
        "chatSpawnCall": run_mcp_probe(&c, &no_spawn_sess.id, &mut no_spawn_ev, "call_mcp_tool hyprlayer/spawn_agent", "ns-spawn-c").await,
        "chatMessageCall": run_mcp_probe(&c, &no_spawn_sess.id, &mut no_spawn_ev, "call_mcp_tool hyprlayer/message_agent", "ns-msg-c").await,
    });
    drop(no_spawn_ev);
    let _ = c.kill_session(no_spawn_sess.id.clone()).await;
    stopped(&c, &no_spawn_sess.id).await;

    let (read_only_sess, _, _, mut read_only_ev) = c
        .start_stage_session_stream(
            ws_id.clone(),
            Stage::General,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Auto),
                agent_key: Some(read_only_key),
                ..Default::default()
            },
        )
        .await
        .expect("start read-only chat");
    j.alias(&read_only_sess.id, "$READ_ONLY_CHAT");
    c.launch_and_converse(read_only_sess.id.clone())
        .await
        .expect("launch read-only chat");
    let _ = recv_until(&mut read_only_ev, is_turn_done).await;
    let read_only_policy = find_agy_policy_path(
        &agy_stub::launches(&sandbox)
            .pop()
            .expect("read-only launch"),
    )
    .expect("read-only policy.json");
    let read_only_verdicts = json!({
        "hookSpawnCall": run_agy_stage_guard(&read_only_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer", "ToolName": "spawn_agent", "Arguments": {} })).await,
        "hookListWsCall": run_agy_stage_guard(&read_only_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer", "ToolName": "list_workstreams", "Arguments": {} })).await,
        "chatSpawnCall": run_mcp_probe(&c, &read_only_sess.id, &mut read_only_ev, "call_mcp_tool hyprlayer/spawn_agent", "ro-spawn-c").await,
        "chatListWsCall": run_mcp_probe(&c, &read_only_sess.id, &mut read_only_ev, "call_mcp_tool hyprlayer/list_workstreams", "ro-list-c").await,
    });
    drop(read_only_ev);
    let _ = c.kill_session(read_only_sess.id.clone()).await;
    stopped(&c, &read_only_sess.id).await;

    let (rules_sess, _, _, mut rules_ev) = c
        .start_stage_session_stream(
            ws_id.clone(),
            Stage::General,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Auto),
                agent_key: Some(mcp_rules_key),
                ..Default::default()
            },
        )
        .await
        .expect("start mcp-rules chat");
    j.alias(&rules_sess.id, "$MCP_RULES_CHAT");
    c.launch_and_converse(rules_sess.id.clone())
        .await
        .expect("launch mcp-rules chat");
    let _ = recv_until(&mut rules_ev, is_turn_done).await;
    let rules_policy = find_agy_policy_path(
        &agy_stub::launches(&sandbox)
            .pop()
            .expect("mcp-rules launch"),
    )
    .expect("mcp-rules policy.json");
    let rules_hook_auto_verdicts = (
        run_agy_stage_guard(
            &rules_policy,
            "mcp__hyprlayer__create_workstream",
            json!({}),
        )
        .await,
        run_agy_stage_guard(
            &rules_policy,
            "call_mcp_tool",
            json!({ "ServerName": "hyprlayer", "ToolName": "create_workstream", "Arguments": {} }),
        )
        .await,
        run_agy_stage_guard(&rules_policy, "mcp__hyprlayer__message_agent", json!({})).await,
        run_agy_stage_guard(
            &rules_policy,
            "call_mcp_tool",
            json!({ "ServerName": "hyprlayer", "ToolName": "message_agent", "Arguments": {} }),
        )
        .await,
        run_agy_stage_guard(&rules_policy, "mcp__hyprlayer__list_agents", json!({})).await,
        run_agy_stage_guard(
            &rules_policy,
            "call_mcp_tool",
            json!({ "ServerName": "hyprlayer", "ToolName": "queue_add", "Arguments": {} }),
        )
        .await,
    );
    let rules_chat_auto_verdicts = (
        run_mcp_probe(
            &c,
            &rules_sess.id,
            &mut rules_ev,
            "mcp__hyprlayer__create_workstream {}",
            "mr-deny-p",
        )
        .await,
        run_mcp_probe(
            &c,
            &rules_sess.id,
            &mut rules_ev,
            "call_mcp_tool hyprlayer/create_workstream",
            "mr-deny-c",
        )
        .await,
        run_mcp_probe(
            &c,
            &rules_sess.id,
            &mut rules_ev,
            "mcp__hyprlayer__message_agent {}",
            "mr-ask-p",
        )
        .await,
        run_mcp_probe(
            &c,
            &rules_sess.id,
            &mut rules_ev,
            "call_mcp_tool hyprlayer/message_agent",
            "mr-ask-c",
        )
        .await,
        run_mcp_probe(
            &c,
            &rules_sess.id,
            &mut rules_ev,
            "mcp__hyprlayer__list_agents {}",
            "mr-allow-p",
        )
        .await,
        run_mcp_probe(
            &c,
            &rules_sess.id,
            &mut rules_ev,
            "call_mcp_tool hyprlayer/queue_add",
            "mr-allow-c",
        )
        .await,
    );
    drop(rules_ev);
    let (_, _, _, mut rules_da_ev) = c
        .restart_session_stream(
            rules_sess.id.clone(),
            None,
            None,
            Some(PermissionMode::DontAsk),
        )
        .await
        .expect("restart mcp-rules chat in DontAsk");
    let rules_da_policy = find_agy_policy_path(
        &agy_stub::launches(&sandbox)
            .pop()
            .expect("mcp-rules dontAsk launch"),
    )
    .expect("mcp-rules dontAsk policy.json");
    let rules_verdicts = json!({
        "hookDenyPrefixed": rules_hook_auto_verdicts.0,
        "hookDenyCall": rules_hook_auto_verdicts.1,
        "hookAskPrefixed": rules_hook_auto_verdicts.2,
        "hookAskCall": rules_hook_auto_verdicts.3,
        "hookAskDontAskPrefixed": run_agy_stage_guard(&rules_da_policy, "mcp__hyprlayer__message_agent", json!({})).await,
        "hookAllowPrefixed": rules_hook_auto_verdicts.4,
        "hookAllowCall": rules_hook_auto_verdicts.5,
        "chatDenyPrefixed": rules_chat_auto_verdicts.0,
        "chatDenyCall": rules_chat_auto_verdicts.1,
        "chatAskPrefixed": rules_chat_auto_verdicts.2,
        "chatAskCall": rules_chat_auto_verdicts.3,
        "chatAskDontAskPrefixed": run_mcp_probe(&c, &rules_sess.id, &mut rules_da_ev, "mcp__hyprlayer__message_agent {}", "mr-ask-da-p").await,
        "chatAskDontAskCall": run_mcp_probe(&c, &rules_sess.id, &mut rules_da_ev, "call_mcp_tool hyprlayer/message_agent", "mr-ask-da-c").await,
        "chatAllowPrefixed": rules_chat_auto_verdicts.4,
        "chatAllowCall": rules_chat_auto_verdicts.5,
        "chatAllowDontAskCall": run_mcp_probe(&c, &rules_sess.id, &mut rules_da_ev, "call_mcp_tool hyprlayer/queue_add", "mr-allow-da-c").await,
    });
    drop(rules_da_ev);
    let _ = c.kill_session(rules_sess.id.clone()).await;
    stopped(&c, &rules_sess.id).await;

    let (no_hl_srv_sess, _, _, mut no_hl_srv_ev) = c
        .start_stage_session_stream(
            ws_id.clone(),
            Stage::General,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Auto),
                agent_key: Some(no_hl_server_key),
                ..Default::default()
            },
        )
        .await
        .expect("start no-hl-server chat");
    j.alias(&no_hl_srv_sess.id, "$NO_HL_SERVER_CHAT");
    c.launch_and_converse(no_hl_srv_sess.id.clone())
        .await
        .expect("launch no-hl-server chat");
    let _ = recv_until(&mut no_hl_srv_ev, is_turn_done).await;
    let no_hl_srv_policy = find_agy_policy_path(
        &agy_stub::launches(&sandbox)
            .pop()
            .expect("no-hl-server launch"),
    )
    .expect("no-hl-server policy.json");
    let disallowed_server_verdicts = json!({
        "hookSpawnPrefixed": run_agy_stage_guard(&no_hl_srv_policy, "mcp__hyprlayer__spawn_agent", json!({})).await,
        "hookMessageCall": run_agy_stage_guard(&no_hl_srv_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer", "ToolName": "message_agent", "Arguments": {} })).await,
        "hookWhoamiPrefixed": run_agy_stage_guard(&no_hl_srv_policy, "mcp__hyprlayer__whoami", json!({})).await,
        "hookOtherServerCall": run_agy_stage_guard(&no_hl_srv_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer_other", "ToolName": "foo", "Arguments": {} })).await,
        "chatSpawnPrefixed": run_mcp_probe(&c, &no_hl_srv_sess.id, &mut no_hl_srv_ev, "mcp__hyprlayer__spawn_agent {}", "nhls-spawn-p").await,
        "chatMessageCall": run_mcp_probe(&c, &no_hl_srv_sess.id, &mut no_hl_srv_ev, "call_mcp_tool hyprlayer/message_agent", "nhls-msg-c").await,
        "chatWhoamiPrefixed": run_mcp_probe(&c, &no_hl_srv_sess.id, &mut no_hl_srv_ev, "mcp__hyprlayer__whoami {}", "nhls-who-p").await,
        "chatOtherServerCall": run_mcp_probe(&c, &no_hl_srv_sess.id, &mut no_hl_srv_ev, "call_mcp_tool hyprlayer_other/foo", "nhls-other-c").await,
    });
    drop(no_hl_srv_ev);
    let _ = c.kill_session(no_hl_srv_sess.id.clone()).await;
    stopped(&c, &no_hl_srv_sess.id).await;

    let (allow_hl_srv_sess, _, _, mut allow_hl_srv_ev) = c
        .start_stage_session_stream(
            ws_id.clone(),
            Stage::General,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Auto),
                agent_key: Some(allow_hl_server_key),
                ..Default::default()
            },
        )
        .await
        .expect("start allow-hl-server chat");
    j.alias(&allow_hl_srv_sess.id, "$ALLOW_HL_SERVER_CHAT");
    c.launch_and_converse(allow_hl_srv_sess.id.clone())
        .await
        .expect("launch allow-hl-server chat");
    let _ = recv_until(&mut allow_hl_srv_ev, is_turn_done).await;
    let allow_hl_srv_policy = find_agy_policy_path(
        &agy_stub::launches(&sandbox)
            .pop()
            .expect("allow-hl-server launch"),
    )
    .expect("allow-hl-server policy.json");
    let allowed_server_verdicts = json!({
        "hookCreatePrefixed": run_agy_stage_guard(&allow_hl_srv_policy, "mcp__hyprlayer__create_workstream", json!({})).await,
        "hookSpawnCall": run_agy_stage_guard(&allow_hl_srv_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer", "ToolName": "spawn_agent", "Arguments": {} })).await,
        "hookOtherCall": run_agy_stage_guard(&allow_hl_srv_policy, "call_mcp_tool", json!({ "ServerName": "other", "ToolName": "create_workstream", "Arguments": {} })).await,
        "chatCreatePrefixed": run_mcp_probe(&c, &allow_hl_srv_sess.id, &mut allow_hl_srv_ev, "mcp__hyprlayer__create_workstream {}", "ahls-create-p").await,
        "chatSpawnCall": run_mcp_probe(&c, &allow_hl_srv_sess.id, &mut allow_hl_srv_ev, "call_mcp_tool hyprlayer/spawn_agent", "ahls-spawn-c").await,
        "chatOtherCall": run_mcp_probe(&c, &allow_hl_srv_sess.id, &mut allow_hl_srv_ev, "call_mcp_tool other/create_workstream", "ahls-other-c").await,
    });
    drop(allow_hl_srv_ev);
    let _ = c.kill_session(allow_hl_srv_sess.id.clone()).await;
    stopped(&c, &allow_hl_srv_sess.id).await;

    let (deny_hl_rule_sess, _, _, mut deny_hl_rule_ev) = c
        .start_stage_session_stream(
            ws_id.clone(),
            Stage::General,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Auto),
                agent_key: Some(deny_hl_rule_key),
                ..Default::default()
            },
        )
        .await
        .expect("start deny-hl-server-rule chat");
    j.alias(&deny_hl_rule_sess.id, "$DENY_HL_RULE_CHAT");
    c.launch_and_converse(deny_hl_rule_sess.id.clone())
        .await
        .expect("launch deny-hl-server-rule chat");
    let _ = recv_until(&mut deny_hl_rule_ev, is_turn_done).await;
    let deny_hl_rule_policy = find_agy_policy_path(
        &agy_stub::launches(&sandbox)
            .pop()
            .expect("deny-hl-server-rule launch"),
    )
    .expect("deny-hl-server-rule policy.json");
    let deny_server_rule_verdicts = json!({
        "hookCreatePrefixed": run_agy_stage_guard(&deny_hl_rule_policy, "mcp__hyprlayer__create_workstream", json!({})).await,
        "hookMessageCall": run_agy_stage_guard(&deny_hl_rule_policy, "call_mcp_tool", json!({ "ServerName": "hyprlayer", "ToolName": "message_agent", "Arguments": {} })).await,
        "hookOtherCall": run_agy_stage_guard(&deny_hl_rule_policy, "call_mcp_tool", json!({ "ServerName": "other", "ToolName": "create_workstream", "Arguments": {} })).await,
        "chatCreatePrefixed": run_mcp_probe(&c, &deny_hl_rule_sess.id, &mut deny_hl_rule_ev, "mcp__hyprlayer__create_workstream {}", "dhls-create-p").await,
        "chatMessageCall": run_mcp_probe(&c, &deny_hl_rule_sess.id, &mut deny_hl_rule_ev, "call_mcp_tool hyprlayer/message_agent", "dhls-msg-c").await,
        "chatOtherCall": run_mcp_probe(&c, &deny_hl_rule_sess.id, &mut deny_hl_rule_ev, "call_mcp_tool other/create_workstream", "dhls-other-c").await,
    });
    drop(deny_hl_rule_ev);
    let _ = c.kill_session(deny_hl_rule_sess.id.clone()).await;
    stopped(&c, &deny_hl_rule_sess.id).await;

    let workshop_mcp_evidence = json!({
        "disallowed": no_spawn_verdicts,
        "allowed": read_only_verdicts,
        "rules": rules_verdicts,
        "disallowedServer": disallowed_server_verdicts,
        "allowedServer": allowed_server_verdicts,
        "denyServerRule": deny_server_rule_verdicts,
    });
    j.guard(
        "disallowed_tools matches exact tools and plain server names without prefix bleed, allowed_tools keeps read exemption and honors plain server names, and deny/ask rules (including plain server names) override MCP auto-approval",
        no_spawn_verdicts
            == json!({
                "hookSpawnPrefixed": "deny",
                "hookSpawnCall": "deny",
                "hookMessageCall": "allow",
                "chatSpawnPrefixed": "denied",
                "chatSpawnCall": "denied",
                "chatMessageCall": "allowed",
            })
            && read_only_verdicts
                == json!({
                    "hookSpawnCall": "deny",
                    "hookListWsCall": "allow",
                    "chatSpawnCall": "denied",
                    "chatListWsCall": "allowed",
                })
            && rules_verdicts
                == json!({
                    "hookDenyPrefixed": "deny",
                    "hookDenyCall": "deny",
                    "hookAskPrefixed": "force_ask",
                    "hookAskCall": "force_ask",
                    "hookAskDontAskPrefixed": "deny",
                    "hookAllowPrefixed": "allow",
                    "hookAllowCall": "allow",
                    "chatDenyPrefixed": "denied",
                    "chatDenyCall": "denied",
                    "chatAskPrefixed": "asked",
                    "chatAskCall": "asked",
                    "chatAskDontAskPrefixed": "denied",
                    "chatAskDontAskCall": "denied",
                    "chatAllowPrefixed": "allowed",
                    "chatAllowCall": "allowed",
                    "chatAllowDontAskCall": "allowed",
                })
            && disallowed_server_verdicts
                == json!({
                    "hookSpawnPrefixed": "deny",
                    "hookMessageCall": "deny",
                    "hookWhoamiPrefixed": "deny",
                    "hookOtherServerCall": "allow",
                    "chatSpawnPrefixed": "denied",
                    "chatMessageCall": "denied",
                    "chatWhoamiPrefixed": "denied",
                    "chatOtherServerCall": "asked",
                })
            && allowed_server_verdicts
                == json!({
                    "hookCreatePrefixed": "allow",
                    "hookSpawnCall": "allow",
                    "hookOtherCall": "deny",
                    "chatCreatePrefixed": "allowed",
                    "chatSpawnCall": "allowed",
                    "chatOtherCall": "denied",
                })
            && deny_server_rule_verdicts
                == json!({
                    "hookCreatePrefixed": "deny",
                    "hookMessageCall": "deny",
                    "hookOtherCall": "allow",
                    "chatCreatePrefixed": "denied",
                    "chatMessageCall": "denied",
                    "chatOtherCall": "asked",
                }),
        workshop_mcp_evidence,
    );

    server.shutdown(&c).await;
    j.finish();
}

async fn run_mcp_probe(
    c: &RpcClient,
    session_id: &str,
    events: &mut EventStream<SessionEvent>,
    tool_spec: &str,
    cmid: &str,
) -> &'static str {
    send_msg(c, session_id, &format!("E2E_HOOK_TEST {tool_spec}"), cmid).await;
    let mut seen = recv_until(events, |e| is_permission_ask(e) || is_turn_done(e)).await;
    if let Some(req_id) = first_permission_ask_id(&seen) {
        c.respond_permission(session_id.to_string(), req_id, false, None)
            .await
            .expect("deny probed permission ask");
        seen.extend(recv_until(events, is_turn_done).await);
        return "asked";
    }
    let reply = last_assistant_text(&seen).unwrap_or_default();
    if reply == "hook-allowed" || reply == "ask-result: allow" {
        "allowed"
    } else if reply.starts_with("hook-denied:")
        || reply == "ask-result: deny"
        || reply.starts_with("echo: Hyprlayer denied the previous tool call:")
    {
        "denied"
    } else {
        "unexpected"
    }
}

async fn probe_mcp_all_modes(c: &RpcClient, session_id: &str, tag: &str) -> Value {
    let mut modes = serde_json::Map::new();
    for (mode_label, mode) in [
        ("default", PermissionMode::Default),
        ("acceptEdits", PermissionMode::AcceptEdits),
        ("auto", PermissionMode::Auto),
        ("plan", PermissionMode::Plan),
        ("dontAsk", PermissionMode::DontAsk),
        ("bypass", PermissionMode::BypassPermissions),
    ] {
        let (_, _, _, mut mode_ev) = c
            .restart_session_stream(session_id.to_string(), None, None, Some(mode))
            .await
            .expect("restart session for MCP mode matrix");
        let mut results = serde_json::Map::new();
        for (case, spec) in [
            ("hlReadPrefixed", "mcp__hyprlayer__whoami {}"),
            ("hlReadCall", "call_mcp_tool hyprlayer/whoami"),
            ("hlActionPrefixed", "mcp__hyprlayer__create_workstream {}"),
            ("hlActionCall", "call_mcp_tool hyprlayer/message_agent"),
            ("hlBogusPrefixed", "mcp__hyprlayer__bogus_tool {}"),
            ("hlBogusCall", "call_mcp_tool hyprlayer/bogus_tool"),
            ("otherPrefixed", "mcp__other__create_workstream {}"),
            ("otherCall", "call_mcp_tool other/create_workstream"),
        ] {
            let outcome = run_mcp_probe(
                c,
                session_id,
                &mut mode_ev,
                spec,
                &format!("mcp-{tag}-{mode_label}-{case}"),
            )
            .await;
            results.insert(case.into(), outcome.into());
        }
        drop(mode_ev);
        modes.insert(mode_label.into(), Value::Object(results));
    }
    Value::Object(modes)
}

fn expected_mcp_mode_matrix() -> Value {
    let mut modes = serde_json::Map::new();
    for (mode_label, non_hl) in [
        ("default", "asked"),
        ("acceptEdits", "asked"),
        ("auto", "asked"),
        ("plan", "asked"),
        ("dontAsk", "denied"),
        ("bypass", "allowed"),
    ] {
        let mut results = serde_json::Map::new();
        for (case, expected) in [
            ("hlReadPrefixed", "allowed"),
            ("hlReadCall", "allowed"),
            ("hlActionPrefixed", "allowed"),
            ("hlActionCall", "allowed"),
            ("hlBogusPrefixed", non_hl),
            ("hlBogusCall", non_hl),
            ("otherPrefixed", non_hl),
            ("otherCall", non_hl),
        ] {
            results.insert(case.into(), expected.into());
        }
        modes.insert(mode_label.into(), Value::Object(results));
    }
    Value::Object(modes)
}

async fn wait_pty_agent(
    c: &RpcClient,
    ws_id: &str,
    tid: &str,
    mut check: impl FnMut(&PtyAgent) -> bool,
) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if c.list_pty_agents(Some(ws_id.to_string()))
            .await
            .ok()
            .and_then(|agents| agents.into_iter().find(|a| a.terminal_id == tid))
            .is_some_and(|a| check(&a))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn run_agy_hook(
    event: &str,
    payload: Value,
    env: &[(String, String)],
) -> (i32, String, Duration) {
    let started = Instant::now();
    let mut cmd = tokio::process::Command::new(server_binary());
    cmd.args(["hook", "antigravity", event])
        .env_remove("HYPRLAYER_SOCKET")
        .env_remove("HYPRLAYER_AGENT_TOKEN")
        .env_remove("HYPRLAYER_CTL")
        .env_remove("HYPRLAYER_WORKSTREAM_ID")
        .env_remove("HYPRLAYER_SESSION_ID")
        .env_remove("HYPRLAYER_TERMINAL_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn hook antigravity");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes()).await;
        drop(stdin);
    }
    let output = tokio::time::timeout(IO, child.wait_with_output())
        .await
        .expect("hook antigravity timeout")
        .expect("hook antigravity output");
    let elapsed = started.elapsed();
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (code, stdout, elapsed)
}

fn find_agy_policy_path(launch: &Value) -> Option<PathBuf> {
    let add_dirs = launch.get("addDirs")?.as_array()?;
    for dir in add_dirs {
        let path = PathBuf::from(dir.as_str()?)
            .join(".agents")
            .join("policy.json");
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

async fn run_agy_stage_guard(policy_path: &Path, tool_name: &str, args: Value) -> String {
    let payload = json!({
        "toolCall": {
            "name": tool_name,
            "args": args,
        },
        "cwd": ".",
    });
    let mut child = tokio::process::Command::new(server_binary())
        .args(["stage-guard", &policy_path.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stage-guard");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes()).await;
        drop(stdin);
    }
    let output = tokio::time::timeout(IO, child.wait_with_output())
        .await
        .expect("stage-guard timeout")
        .expect("stage-guard output");
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    body.get("decision")
        .and_then(Value::as_str)
        .unwrap_or("invalid")
        .to_string()
}

async fn connect_raw_client(
    socket: &Path,
    features: Vec<String>,
) -> (
    FrameReader<tokio::io::ReadHalf<hyprlayer_e2e::wire::ClientStream>>,
    FrameWriter<tokio::io::WriteHalf<hyprlayer_e2e::wire::ClientStream>>,
) {
    let stream = hyprlayer_e2e::wire::connect(socket)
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
            features,
            stream_window: None,
            os: None,
        })
        .await
        .expect("send raw hello");
    (reader, writer)
}

async fn raw_call_err<R: tokio::io::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    reader: &mut FrameReader<R>,
    writer: &mut FrameWriter<W>,
    id: u64,
    body: Value,
    label: &str,
) -> String {
    let frame = json!({ "request": { "id": id, "body": body } }).to_string();
    writer
        .write_bytes(&encode_control(&frame))
        .await
        .expect("write raw request");
    match next_control(reader).await {
        Control::Response {
            id: reply_id,
            outcome: Outcome::Err(err),
        } => {
            assert_eq!(reply_id, id, "{label}: response id matches");
            err.message
        }
        other => panic!("{label}: expected error, got {other:?}"),
    }
}

async fn raw_stream_err<R: tokio::io::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    reader: &mut FrameReader<R>,
    writer: &mut FrameWriter<W>,
    id: u64,
    body: Value,
    label: &str,
) -> String {
    let frame = json!({ "stream_request": { "id": id, "body": body } }).to_string();
    writer
        .write_bytes(&encode_control(&frame))
        .await
        .expect("write raw stream request");
    match next_control(reader).await {
        Control::StreamResponse {
            id: reply_id,
            outcome: Outcome::Err(err),
        } => {
            assert_eq!(reply_id, id, "{label}: stream response id matches");
            err.message
        }
        other => panic!("{label}: expected stream error, got {other:?}"),
    }
}

async fn assert_old_client_session_and_stream_blocked(
    rd: &mut FrameReader<tokio::io::ReadHalf<hyprlayer_e2e::wire::ClientStream>>,
    wr: &mut FrameWriter<tokio::io::WriteHalf<hyprlayer_e2e::wire::ClientStream>>,
    agy_sid: &str,
    want: &str,
) {
    let session_checks: Vec<(&str, Value)> = vec![
        (
            "send_chat_message",
            json!({ "send_chat_message": { "session_id": agy_sid, "text": "nope", "attached_docs": [] } }),
        ),
        (
            "send_message_now",
            json!({ "send_message_now": { "session_id": agy_sid, "text": "nope", "attached_docs": [] } }),
        ),
        (
            "send_user_message",
            json!({ "send_user_message": { "session_id": agy_sid, "text": "nope", "attached_docs": [] } }),
        ),
        (
            "send_queued_now",
            json!({ "send_queued_now": { "session_id": agy_sid } }),
        ),
        (
            "clear_lead",
            json!({ "clear_lead": { "session_id": agy_sid } }),
        ),
    ];
    for (idx, (label, body)) in session_checks.into_iter().enumerate() {
        let err = raw_call_err(rd, wr, 10 + idx as u64, body, label).await;
        assert_eq!(err, want, "{label} error message");
    }

    let stream_checks: Vec<(&str, Value)> = vec![
        (
            "resume_session",
            json!({ "resume_session": { "session_id": agy_sid } }),
        ),
        (
            "restart_session",
            json!({ "restart_session": { "session_id": agy_sid } }),
        ),
        (
            "rewind_session",
            json!({ "rewind_session": { "session_id": agy_sid, "user_turn": 0 } }),
        ),
    ];
    for (idx, (label, body)) in stream_checks.into_iter().enumerate() {
        let err = raw_stream_err(rd, wr, 30 + idx as u64, body, label).await;
        assert_eq!(err, want, "{label} stream error message");
    }
}

async fn wait_question_request_id(c: &RpcClient, session_id: &str) -> String {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let log = c
            .get_session_log(session_id.to_string())
            .await
            .expect("get_session_log");
        if let Some(id) = log.iter().rev().find_map(|entry| match &entry.event {
            SessionEvent::QuestionAsk { request_id, .. } => Some(request_id.clone()),
            _ => None,
        }) {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for QuestionAsk on {session_id}");
}

async fn verify_older_client_on_sitting_claude_lead(
    sandbox: &Sandbox,
    c: &RpcClient,
    project: &str,
    claude_sid: &str,
    want: &str,
) {
    goal_stub::control_for(sandbox, claude_sid, "ask-question", "");
    let _ = c
        .send_chat_message(
            claude_sid.to_string(),
            "E2E_CLAUDE_QUESTION".into(),
            Vec::new(),
            None,
            None,
            None,
        )
        .await
        .expect("prompt Claude Lead to ask question");
    let req_id = wait_question_request_id(c, claude_sid).await;
    goal_stub::clear_for(sandbox, claude_sid, "ask-question");

    c.set_lead_harness(project.to_string(), Some(Harness::Antigravity))
        .await
        .expect("set Antigravity while Claude sits");

    let partial_features = Features {
        flow_control: false,
        link_credit: false,
        antigravity_harness: true,
        antigravity_lead: false,
        ..Features::ALL
    }
    .names();
    let (mut rd2, mut wr2) = connect_raw_client(&sandbox.socket(), partial_features).await;

    let handoff_err = raw_call_err(
        &mut rd2,
        &mut wr2,
        1,
        json!({ "send_chat_message": { "session_id": claude_sid, "text": "must not hand off", "attached_docs": [] } }),
        "send_chat_message_handoff",
    )
    .await;
    assert_eq!(handoff_err, want);

    let now_err = raw_call_err(
        &mut rd2,
        &mut wr2,
        2,
        json!({ "send_message_now": { "session_id": claude_sid, "text": "must not hand off now", "attached_docs": [] } }),
        "send_message_now_handoff",
    )
    .await;
    assert_eq!(now_err, want);

    let _answered = raw_call(
        &mut rd2,
        &mut wr2,
        3,
        json!({
            "answer_question": {
                "session_id": claude_sid,
                "request_id": req_id,
                "answers": { "Ship it?": "Yes" }
            }
        }),
        "answer_question",
    )
    .await;
    turns_done(c, claude_sid, 2).await;
    wait_idle(c, claude_sid).await;

    let restarted = raw_call(
        &mut rd2,
        &mut wr2,
        4,
        json!({ "restart_lead": { "project_path": project } }),
        "restart_lead",
    )
    .await;
    assert_eq!(
        restarted,
        json!(true),
        "older client can restart sitting Claude Lead"
    );

    let still_claude = c
        .list_leads()
        .await
        .expect("list_leads")
        .into_iter()
        .find(|l| l.project_path == project)
        .expect("lead view");
    assert_eq!(
        still_claude.session_id.as_deref(),
        Some(claude_sid),
        "sitting Claude Lead stays seated"
    );
    assert_eq!(still_claude.session_harness, Some(Harness::Claude));

    verify_older_client_when_leads_disabled(c, &mut rd2, &mut wr2, claude_sid).await;
    drop((rd2, wr2));
}

async fn verify_older_client_when_leads_disabled(
    c: &RpcClient,
    rd: &mut FrameReader<tokio::io::ReadHalf<hyprlayer_e2e::wire::ClientStream>>,
    wr: &mut FrameWriter<tokio::io::WriteHalf<hyprlayer_e2e::wire::ClientStream>>,
    claude_sid: &str,
) {
    let mut settings = c.get_app_settings().await.expect("get_app_settings");
    let mut lead = settings.agent_control.lead();
    lead.enabled = false;
    settings.agent_control.lead = Some(lead);
    c.set_app_settings(settings)
        .await
        .expect("disable Leads in settings");

    let successor = raw_call(
        rd,
        wr,
        5,
        json!({
            "send_chat_message": {
                "session_id": claude_sid,
                "text": "E2E_LEADS_OFF_TO_CLAUDE",
                "attached_docs": []
            }
        }),
        "send_chat_message",
    )
    .await;
    assert_eq!(
        successor,
        Value::Null,
        "with Leads off, send goes straight to Claude without handing off"
    );
    turns_done(c, claude_sid, 3).await;
    let log = c
        .get_session_log(claude_sid.to_string())
        .await
        .expect("get_session_log");
    assert!(
        log.iter().any(|entry| matches!(
            &entry.event,
            SessionEvent::UserMessage { text, .. } if text.contains("E2E_LEADS_OFF_TO_CLAUDE")
        )),
        "expected older client's message in Claude session log"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_antigravity_older_client_blocked() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    agy_stub::set_version(&sandbox, "1.6.7");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    announce_targeted(&c).await;
    let mut j = Journey::new("lead_antigravity_older_client_blocked", &sandbox);
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_harness(&mut j, &c, &project, Harness::Antigravity).await;

    let pre_features = Features {
        flow_control: false,
        link_credit: false,
        antigravity_harness: false,
        antigravity_lead: false,
        ..Features::ALL
    }
    .names();
    let (mut rd, mut wr) = connect_raw_client(&sandbox.socket(), pre_features).await;
    let want =
        "This project's Lead runs on Antigravity. Update Hyprlayer on this device to talk to it.";

    let project_checks: Vec<(&str, Value)> = vec![
        (
            "message_lead",
            json!({ "message_lead": { "project_path": project, "text": "hello from old client" } }),
        ),
        (
            "send_to_lead",
            json!({ "send_to_lead": { "project_path": project, "send": { "text": "retry from old client" } } }),
        ),
    ];
    for (idx, (label, body)) in project_checks.into_iter().enumerate() {
        let err = raw_call_err(&mut rd, &mut wr, 1 + idx as u64, body, label).await;
        assert_eq!(err, want, "{label} error message");
    }

    let lead_after_blocked = c
        .list_leads()
        .await
        .expect("list_leads")
        .into_iter()
        .find(|l| l.project_path == project)
        .expect("project lead view");
    assert!(
        lead_after_blocked.session_id.is_none(),
        "blocked older client must not start a Lead session, got {:?}",
        lead_after_blocked.session_id
    );

    let agy_sid = message_lead(&mut j, &c, &project, "E2E_NEW_CLIENT_OK")
        .await
        .expect("newer client talks to Antigravity Lead");
    turns_done(&c, &agy_sid, 1).await;

    let restart_err = raw_call_err(
        &mut rd,
        &mut wr,
        5,
        json!({ "restart_lead": { "project_path": project } }),
        "restart_lead",
    )
    .await;
    assert_eq!(restart_err, want, "restart_lead error message");
    assert_old_client_session_and_stream_blocked(&mut rd, &mut wr, &agy_sid, want).await;

    set_harness(&mut j, &c, &project, Harness::Claude).await;
    let claude_sid = message_lead(&mut j, &c, &project, "E2E_CLAUDE_LEAD")
        .await
        .expect("start Claude Lead");
    turns_done(&c, &claude_sid, 1).await;
    verify_older_client_on_sitting_claude_lead(&sandbox, &c, &project, &claude_sid, want).await;

    drop((rd, wr));
    server.shutdown(&c).await;
}
