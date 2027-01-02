use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use hyprlayer_core::models::{
    AgentControlLevel, Goal, GoalCheck, GoalLimits, GoalSource, GoalSpec, QuestionAnswers,
};
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, LogCursor, PermissionMode, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{McpDriver, agent_env, env_var, set_level, tool_text};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, agy_stub, eventually, goal_stub, json, text,
};
use hyprlayer_proto::frame::encode_control;
use hyprlayer_proto::{Features, Outcome, PROTOCOL_VERSION};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};

const IO: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(500);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_acp() {
    let sandbox = Sandbox::new();
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    let settings_path = sandbox.app_config.join("settings.json");
    let mut initial_settings = sandbox.read_json(&settings_path);
    initial_settings["worktreeRoot"] =
        json!(sandbox.home.join("my worktrees").display().to_string());
    std::fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&initial_settings).expect("encode settings"),
    )
    .expect("write worktreeRoot");
    let repo = sandbox.fixture_repo("my demo repo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("antigravity_acp", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    announce_targeted(&client).await;

    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let mut settings = client.get_app_settings().await.expect("get_app_settings");
    settings.tab_titles.enabled = false;
    client
        .set_app_settings(settings)
        .await
        .expect("disable tab titles initially");

    let view = create_workstream(&mut j, &client, &project, "Agy ACP").await;
    let ws = text(&view, "/item/id");
    let worktree_path = text(&view, "/item/worktreePath");
    let thoughts_root = sandbox.home.join("thoughts");

    j.step("probe reports signed-in grouped models, signed-out, and propagates errors");
    let signed_in = client
        .antigravity_probe()
        .await
        .expect("signed-in antigravity_probe");
    agy_stub::set_probe_mode(&sandbox, "signed_out");
    let signed_out = client
        .antigravity_probe()
        .await
        .expect("signed-out antigravity_probe");
    agy_stub::set_probe_mode(&sandbox, "error");
    let probe_err = client
        .antigravity_probe()
        .await
        .expect_err("error antigravity_probe fails");
    agy_stub::set_probe_mode(&sandbox, "signed_in");
    let model_summary: Vec<Value> = signed_in
        .models
        .iter()
        .map(|m| {
            json!({
                "id": m.id,
                "displayName": m.display_name,
                "supportedEfforts": m.supported_efforts,
                "defaultEffort": m.default_effort,
            })
        })
        .collect();
    j.guard(
        "signed-in probe groups effort variants with default_effort None",
        signed_in.signed_in
            && model_summary
                == [
                    json!({
                        "id": "gemini-4-neon",
                        "displayName": "Gemini Neon",
                        "supportedEfforts": ["low", "high"],
                        "defaultEffort": null,
                    }),
                    json!({
                        "id": "gemini-4-carbon",
                        "displayName": "Gemini Carbon",
                        "supportedEfforts": ["low", "medium"],
                        "defaultEffort": null,
                    }),
                    json!({
                        "id": "gemini-pro-orchestrator-neon",
                        "displayName": "Orchestrator (Neon)",
                        "supportedEfforts": [],
                        "defaultEffort": null,
                    }),
                ],
        json!({ "signedIn": signed_in.signed_in, "models": model_summary }),
    );
    j.guard(
        "signed-out probe succeeds with signed_in false and network error fails with Err",
        !signed_out.signed_in
            && signed_out.models.is_empty()
            && probe_err.code == "antigravity_unchecked"
            && probe_err.message.contains("network unreachable"),
        json!({
            "signedOut": signed_out.signed_in,
            "signedOutModels": signed_out.models.len(),
            "errorCode": probe_err.code,
            "errorMentionsNetwork": probe_err.message.contains("network unreachable"),
        }),
    );

    j.step(
        "streaming turn normalizes thinking, tools, diff, usage, title, and MCP read auto-allow",
    );
    let (session, _prompt, _stream_id, mut events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::Implement,
            "E2E_STREAM".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                client_message_id: Some("stream-1".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    let id = session.id.clone();
    j.alias(&id, "$S_MAIN");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let stream_events = recv_until(&mut events, is_turn_done).await;
    let init = stream_events.iter().find_map(|e| match e {
        SessionEvent::Init {
            provider_session_id,
            model,
            mcp_servers,
        } => Some(json!({
            "providerSessionId": provider_session_id,
            "model": model,
            "mcpServers": mcp_servers,
        })),
        _ => None,
    });
    let thinking = stream_events.iter().find_map(|e| match e {
        SessionEvent::Thinking { text, .. } => Some(text.clone()),
        _ => None,
    });
    let tools: Vec<Value> = stream_events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ToolUse { name, input, .. } => {
                let parsed: Value = serde_json::from_str(input).unwrap_or(Value::Null);
                Some(json!({ "name": name, "input": parsed }))
            }
            _ => None,
        })
        .collect();
    let tool_results_ok = stream_events
        .iter()
        .filter(|e| {
            matches!(
                e,
                SessionEvent::ToolResult {
                    is_error: false,
                    ..
                }
            )
        })
        .count();
    let context_window = stream_events.iter().find_map(|e| match e {
        SessionEvent::ContextWindow { tokens } => Some(*tokens),
        _ => None,
    });
    let first_usage = stream_events.iter().find_map(|e| match e {
        SessionEvent::Usage {
            context_tokens,
            thread_tokens,
        } => Some(json!({ "contextTokens": context_tokens, "threadTokens": thread_tokens })),
        _ => None,
    });
    let stream_reply = last_assistant_text(&stream_events);
    let stream_thread_tokens = last_turn_done_tokens(&stream_events);
    let title_persisted = wait_for_title(&client, &ws, &id, "Streamed Agy Title").await;
    j.guard(
        "stream turn emits Init base model, thinking, Read/Edit tools, usage without context window, and persists title",
        init == Some(json!({
            "providerSessionId": "00000000-0000-4000-8000-000000000001",
            "model": "gemini-4-neon",
            "mcpServers": ["hyprlayer"],
        }))
            && thinking.as_deref() == Some("Checking files before editing.")
            && tools
                == [
                    json!({
                        "name": "Read",
                        "input": { "file_path": "README.md", "offset": 1, "end_line": 10 },
                    }),
                    json!({
                        "name": "Edit",
                        "input": {
                            "file_path": "README.md",
                            "old_string": "# demo",
                            "new_string": "# demo updated",
                        },
                    }),
                ]
            && tool_results_ok == 2
            && context_window.is_none()
            && first_usage == Some(json!({ "contextTokens": 1200, "threadTokens": 1200 }))
            && stream_reply.as_deref() == Some("Streamed reply.")
            && stream_thread_tokens == Some(1200)
            && title_persisted.as_deref() == Some("Streamed Agy Title"),
        json!({
            "init": init,
            "thinking": thinking,
            "tools": tools,
            "toolResultsOk": tool_results_ok,
            "contextWindow": context_window,
            "usage": first_usage,
            "reply": stream_reply,
            "threadTokens": stream_thread_tokens,
            "title": title_persisted,
        }),
    );

    send(&mut j, &client, &id, "E2E_MCP_READ", "mcp-read-1").await;
    let mcp_events = recv_until(&mut events, is_turn_done).await;
    let mcp_asks = count_permission_asks(&mcp_events);
    let mcp_reply = last_assistant_text(&mcp_events);
    let mcp_tokens = last_turn_done_tokens(&mcp_events);
    send(&mut j, &client, &id, "E2E_STATE", "state-impl").await;
    let state_events = recv_until(&mut events, is_turn_done).await;
    let impl_state = last_assistant_text(&state_events);
    j.guard(
        "hyprlayer read MCP tool auto-allows without asking, thread_tokens grows monotonically, and review notes arrived via systemPrompt.append",
        mcp_asks == 0
            && mcp_reply.as_deref() == Some("mcp-read=allow_once")
            && mcp_tokens > stream_thread_tokens
            && impl_state.as_deref()
                == Some("model=gemini-4-neon effort=high mode=accept-edits bypass=false sys=true mcp=hyprlayer"),
        json!({
            "mcpAsks": mcp_asks,
            "mcpReply": mcp_reply,
            "threadTokensBefore": stream_thread_tokens,
            "threadTokensAfter": mcp_tokens,
            "state": impl_state,
        }),
    );

    j.step("permission allow completes and deny-with-reason continues the turn without premature TurnDone");
    send(&mut j, &client, &id, "E2E_ASK_ALLOW", "ask-allow-1").await;
    let ask_allow_events = recv_until(&mut events, is_permission_ask).await;
    let allow_ask = find_permission_ask(&ask_allow_events);
    let allow_req_id = allow_ask
        .as_ref()
        .map(|(rid, _, _)| rid.clone())
        .unwrap_or_default();
    j.call(
        &client,
        Request::RespondPermission {
            session_id: id.clone(),
            request_id: allow_req_id,
            allow: true,
            message: None,
        },
    )
    .await
    .expect("respond_permission allow");
    let allow_done = recv_until(&mut events, is_turn_done).await;
    let allow_reply = last_assistant_text(&allow_done);
    let allow_resolved = allow_done.iter().any(|e| {
        matches!(
            e,
            SessionEvent::PermissionResolved {
                allow: true,
                withdrawn: false,
                ..
            }
        )
    });

    send(&mut j, &client, &id, "E2E_ASK_DENY", "ask-deny-1").await;
    let ask_deny_events = recv_until(&mut events, is_permission_ask).await;
    let deny_req_id = find_permission_ask(&ask_deny_events)
        .map(|(rid, _, _)| rid)
        .unwrap_or_default();
    j.call(
        &client,
        Request::RespondPermission {
            session_id: id.clone(),
            request_id: deny_req_id,
            allow: false,
            message: Some("use ls instead".into()),
        },
    )
    .await
    .expect("respond_permission deny");
    let deny_done = recv_until(&mut events, is_turn_done).await;
    let deny_quiet = quiet(&mut events).await;
    let deny_turn_dones = deny_done.iter().filter(|e| is_turn_done(e)).count()
        + deny_quiet.iter().filter(|e| is_turn_done(e)).count();
    let deny_reply = last_assistant_text(&deny_done);
    j.guard(
        "allowed permission runs tool and denied permission with reason auto-continues with one TurnDone",
        allow_ask
            .as_ref()
            .is_some_and(|(_, tool, input)| tool == "Bash" && input.contains("echo allowed"))
            && allow_resolved
            && allow_reply.as_deref() == Some("allowed=allow_once")
            && deny_turn_dones == 1
            && deny_reply.as_deref().is_some_and(|r| {
                r.starts_with("heard-feedback:") && r.contains("use ls instead")
            }),
        json!({
            "allowTool": allow_ask.as_ref().map(|(_, tool, _)| tool),
            "allowResolved": allow_resolved,
            "allowReply": allow_reply,
            "denyTurnDones": deny_turn_dones,
            "denyReply": deny_reply,
        }),
    );

    j.step("elicitation/create emits QuestionAsk without duplicate ask_question ToolUse");
    send(&mut j, &client, &id, "E2E_QUESTION", "question-1").await;
    let question_ask_events = recv_until(&mut events, is_question_ask).await;
    let (q_req_id, q_labels) = question_ask_events
        .iter()
        .find_map(|e| match e {
            SessionEvent::QuestionAsk {
                request_id,
                questions,
                ..
            } => {
                let labels: Vec<String> = questions
                    .first()
                    .map(|q| q.options.iter().map(|o| o.label.clone()).collect())
                    .unwrap_or_default();
                Some((request_id.clone(), labels))
            }
            _ => None,
        })
        .unwrap_or_default();
    let mut answers = BTreeMap::new();
    answers.insert("Which drink do you want?".to_string(), "Coffee".to_string());
    j.call(
        &client,
        Request::AnswerQuestion {
            session_id: id.clone(),
            request_id: q_req_id,
            answers: QuestionAnswers(answers),
        },
    )
    .await
    .expect("answer_question");
    let question_done = recv_until(&mut events, is_turn_done).await;
    let question_tool_uses = question_ask_events
        .iter()
        .chain(&question_done)
        .filter(|e| matches!(e, SessionEvent::ToolUse { .. }))
        .count();
    let question_reply = last_assistant_text(&question_done);
    let question_answered = question_done.iter().any(|e| {
        matches!(
            e,
            SessionEvent::QuestionAnswered {
                withdrawn: false,
                ..
            }
        )
    });
    j.guard(
        "question surfaces options, suppresses ask_question ToolUse, and delivers selected value",
        q_labels == ["Tea", "Coffee"]
            && question_tool_uses == 0
            && question_answered
            && question_reply.as_deref() == Some("drink=coffee"),
        json!({
            "options": q_labels,
            "toolUses": question_tool_uses,
            "answered": question_answered,
            "reply": question_reply,
        }),
    );

    j.step("mid-turn steer, steer while ask open, and cancel with open ask");
    send(&mut j, &client, &id, "E2E_STEER_HOLD", "steer-base").await;
    let _counting = recv_until(
        &mut events,
        |e| matches!(e, SessionEvent::PartialText { text, .. } if text.contains("counting...")),
    )
    .await;
    send(&mut j, &client, &id, "mention lemons", "steer-mid").await;
    let steer_done = recv_until(&mut events, is_turn_done).await;
    let steer_quiet = quiet(&mut events).await;
    let steer_turn_dones = steer_done.iter().filter(|e| is_turn_done(e)).count()
        + steer_quiet.iter().filter(|e| is_turn_done(e)).count();
    let steer_echo_count = steer_done
        .iter()
        .filter(|e| {
            matches!(
                e,
                SessionEvent::UserMessage {
                    client_message_id: Some(cmid),
                    ..
                } if cmid == "steer-mid"
            )
        })
        .count();
    let counting_pos = steer_done.iter().position(
        |e| matches!(e, SessionEvent::AssistantText { text, .. } if text == "counting... done."),
    );
    let steer_echo_pos = steer_done.iter().position(|e| {
        matches!(
            e,
            SessionEvent::UserMessage {
                client_message_id: Some(cmid),
                ..
            } if cmid == "steer-mid"
        )
    });
    let steered_reply = last_assistant_text(&steer_done);
    j.guard(
        "superseded prompt produces no premature TurnDone and steer echoes once before steered reply",
        steer_turn_dones == 1
            && steer_echo_count == 1
            && matches!((counting_pos, steer_echo_pos), (Some(c), Some(e)) if c < e)
            && steered_reply.as_deref() == Some("steered: mention lemons"),
        json!({
            "turnDones": steer_turn_dones,
            "steerEchoCount": steer_echo_count,
            "countingBeforeSteer": matches!((counting_pos, steer_echo_pos), (Some(c), Some(e)) if c < e),
            "reply": steered_reply,
        }),
    );

    send(&mut j, &client, &id, "E2E_ASK_THEN_STEER", "ask-steer-base").await;
    let ask_steer_open = recv_until(&mut events, is_permission_ask).await;
    let ask_steer_req_id = find_permission_ask(&ask_steer_open)
        .map(|(rid, _, _)| rid)
        .unwrap_or_default();
    send(&mut j, &client, &id, "held behind ask", "ask-steer-held").await;
    j.call(
        &client,
        Request::RespondPermission {
            session_id: id.clone(),
            request_id: ask_steer_req_id,
            allow: true,
            message: None,
        },
    )
    .await
    .expect("respond_permission ask-then-steer");
    let after_ask = recv_until(&mut events, is_turn_done).await;
    let after_ask_quiet = quiet(&mut events).await;
    let after_ask_texts: Vec<String> = after_ask
        .iter()
        .filter_map(|e| match e {
            SessionEvent::AssistantText { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    let held_log_count = client
        .get_session_log(id.clone())
        .await
        .expect("get_session_log")
        .iter()
        .filter(|row| {
            matches!(
                &row.event,
                SessionEvent::UserMessage {
                    client_message_id: Some(cmid),
                    ..
                } if cmid == "ask-steer-held"
            )
        })
        .count();
    j.guard(
        "prompt sent while ask is open waits behind the ask and delivers cleanly once answered",
        after_ask_texts.first().map(String::as_str) == Some("ask-then-steer=allow_once")
            && after_ask_texts.last().map(String::as_str) == Some("echo: held behind ask")
            && held_log_count == 1
            && after_ask_quiet.is_empty(),
        json!({
            "firstReply": after_ask_texts.first(),
            "secondReply": after_ask_texts.last(),
            "heldLogCount": held_log_count,
            "extraEvents": after_ask_quiet.len(),
        }),
    );

    send(&mut j, &client, &id, "E2E_CANCEL_WITH_ASK", "cancel-ask-1").await;
    let cancel_ask_open = recv_until(&mut events, is_permission_ask).await;
    let cancel_req_id = find_permission_ask(&cancel_ask_open)
        .map(|(rid, _, _)| rid)
        .unwrap_or_default();
    j.call(
        &client,
        Request::InterruptSession {
            session_id: id.clone(),
        },
    )
    .await
    .expect("interrupt_session");
    let cancel_done = recv_until(&mut events, is_turn_done).await;
    let withdrawn = cancel_done.iter().any(|e| {
        matches!(
            e,
            SessionEvent::PermissionResolved {
                request_id,
                allow: false,
                withdrawn: true,
                ..
            } if *request_id == cancel_req_id
        )
    });
    let cancel_status = last_turn_done_status(&cancel_done);
    let remaining_open = open_asks(&client, &id).await;
    j.guard(
        "interrupt while ask is open withdraws the ask and ends turn as cancelled",
        withdrawn && cancel_status.as_deref() == Some("cancelled") && remaining_open.is_empty(),
        json!({
            "withdrawn": withdrawn,
            "turnStatus": cancel_status,
            "openAsks": remaining_open.len(),
        }),
    );

    send(&mut j, &client, &id, "E2E_INTERNAL_ERROR", "internal-err-1").await;
    let err_events = recv_until(&mut events, is_turn_done).await;
    let err_quiet = quiet(&mut events).await;
    let err_prompt_count = agy_stub::requests(&sandbox)
        .iter()
        .filter(|req| {
            req["method"] == "session/prompt"
                && req["params"]["prompt"]
                    .to_string()
                    .contains("E2E_INTERNAL_ERROR")
        })
        .count();
    let err_turn_dones = err_events.iter().filter(|e| is_turn_done(e)).count()
        + err_quiet.iter().filter(|e| is_turn_done(e)).count();
    let err_status = last_turn_done_status(&err_events);
    let err_text = last_assistant_text(&err_events);
    let err_working = client
        .list_sessions(ws.clone())
        .await
        .expect("list_sessions after internal error")
        .into_iter()
        .find(|s| s.id == id)
        .map(|s| s.working);
    j.guard(
        "non-ask -32603 error does not resend, emits error text and one failed TurnDone, and settles idle",
        err_prompt_count == 1
            && err_turn_dones == 1
            && err_status.as_deref() == Some("failed")
            && err_text.as_deref() == Some("⚠ Antigravity request failed: internal server error")
            && err_working == Some(false),
        json!({
            "promptCount": err_prompt_count,
            "turnDones": err_turn_dones,
            "turnStatus": err_status,
            "errorText": err_text,
            "workingAfter": err_working,
        }),
    );

    j.step("live model, effort, and mode switches work without relaunch; BypassPermissions and DontAsk relaunch");
    let launches_before_live = agy_stub::launches(&sandbox).len();
    j.call(
        &client,
        Request::SetSessionModel {
            session_id: id.clone(),
            model: Some("gemini-4-carbon".into()),
        },
    )
    .await
    .expect("set_session_model");
    j.call(
        &client,
        Request::SetSessionEffort {
            session_id: id.clone(),
            effort: Some("low".into()),
        },
    )
    .await
    .expect("set_session_effort");
    j.call(
        &client,
        Request::SetSessionPermissionMode {
            session_id: id.clone(),
            mode: Some(PermissionMode::AcceptEdits),
        },
    )
    .await
    .expect("set AcceptEdits");
    send(&mut j, &client, &id, "E2E_STATE", "state-accept-edits").await;
    let state_accept_edits = last_assistant_text(&recv_until(&mut events, is_turn_done).await);

    j.call(
        &client,
        Request::SetSessionPermissionMode {
            session_id: id.clone(),
            mode: Some(PermissionMode::Auto),
        },
    )
    .await
    .expect("set Auto");
    send(&mut j, &client, &id, "E2E_STATE", "state-auto").await;
    let state_auto = last_assistant_text(&recv_until(&mut events, is_turn_done).await);

    j.call(
        &client,
        Request::SetSessionPermissionMode {
            session_id: id.clone(),
            mode: Some(PermissionMode::Plan),
        },
    )
    .await
    .expect("set Plan");
    send(&mut j, &client, &id, "E2E_STATE", "state-plan").await;
    let state_plan = last_assistant_text(&recv_until(&mut events, is_turn_done).await);

    send(&mut j, &client, &id, "E2E_REFUSE_MODE", "refuse-mode-arm").await;
    recv_until(&mut events, is_turn_done).await;
    j.call(
        &client,
        Request::SetSessionPermissionMode {
            session_id: id.clone(),
            mode: Some(PermissionMode::Auto),
        },
    )
    .await
    .expect("send refused set Auto");
    let refused_events = recv_until(&mut events, |e| {
        matches!(e, SessionEvent::ProtocolError { .. })
    })
    .await;
    let rollback_mode = refused_events.iter().find_map(|e| match e {
        SessionEvent::PermissionModeChanged { mode } => Some(*mode),
        _ => None,
    });
    let rollback_error = refused_events.iter().find_map(|e| match e {
        SessionEvent::ProtocolError { detail, raw } => Some((detail.clone(), raw.clone())),
        _ => None,
    });
    let rolled_back_session_mode = client
        .list_active_sessions()
        .await
        .expect("list_active_sessions after refused mode")
        .into_iter()
        .find(|a| a.session.id == id)
        .and_then(|a| a.session.permission_mode);
    send(&mut j, &client, &id, "E2E_STATE", "state-after-refuse").await;
    let state_after_refuse = last_assistant_text(&recv_until(&mut events, is_turn_done).await);
    let launches_after_live = agy_stub::launches(&sandbox).len();

    let bypass_live_err = j
        .call(
            &client,
            Request::SetSessionPermissionMode {
                session_id: id.clone(),
                mode: Some(PermissionMode::BypassPermissions),
            },
        )
        .await
        .err()
        .map(|e| e.message);
    let after_bypass_err = client
        .list_active_sessions()
        .await
        .expect("list_active_sessions after sync refused mode")
        .into_iter()
        .find(|a| a.session.id == id)
        .map(|a| {
            (
                a.session.requested_permission_mode,
                a.session.permission_mode,
            )
        });

    drop(events);
    let (_, _, _, mut events) = client
        .restart_session_stream(
            id.clone(),
            None,
            None,
            Some(PermissionMode::BypassPermissions),
        )
        .await
        .expect("restart in BypassPermissions");
    let bypass_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let bypass_flag = bypass_launch["bypass"].as_bool() == Some(true)
        && argv_has(&bypass_launch, "--dangerously-skip-permissions");
    send(&mut j, &client, &id, "E2E_STATE", "state-bypass").await;
    let state_bypass = last_assistant_text(&recv_until(&mut events, is_turn_done).await);

    drop(events);
    let (_, _, _, mut events) = client
        .restart_session_stream(id.clone(), None, None, Some(PermissionMode::DontAsk))
        .await
        .expect("restart in DontAsk");
    send(&mut j, &client, &id, "E2E_ASK_ALLOW", "dont-ask-1").await;
    let dont_ask_events = recv_until(&mut events, is_turn_done).await;
    let dont_ask_prompts = count_permission_asks(&dont_ask_events);
    let dont_ask_reply = last_assistant_text(&dont_ask_events);
    let pre_restart_tokens = last_turn_done_tokens(&dont_ask_events);
    j.guard(
        "live switches apply with no relaunch, refused mode rolls back with ProtocolError, BypassPermissions requires restart and passes flag, DontAsk auto-denies silently",
        launches_after_live == launches_before_live
            && state_accept_edits.as_deref()
                == Some("model=gemini-4-carbon effort=low mode=accept-edits bypass=false sys=true mcp=hyprlayer")
            && state_auto.as_deref()
                == Some("model=gemini-4-carbon effort=low mode=auto bypass=false sys=true mcp=hyprlayer")
            && state_plan.as_deref()
                == Some("model=gemini-4-carbon effort=low mode=plan bypass=false sys=true mcp=hyprlayer")
            && rollback_mode == Some(PermissionMode::Plan)
            && rollback_error
                .as_ref()
                .is_some_and(|(detail, raw)| {
                    detail.contains("mode not permitted") && raw == "mode not permitted"
                })
            && rolled_back_session_mode == Some(PermissionMode::Plan)
            && state_after_refuse.as_deref()
                == Some("model=gemini-4-carbon effort=low mode=plan bypass=false sys=true mcp=hyprlayer")
            && bypass_live_err
                .as_deref()
                .is_some_and(|m| m.contains("requires restarting Antigravity"))
            && after_bypass_err == Some((Some(PermissionMode::Plan), Some(PermissionMode::Plan)))
            && bypass_flag
            && state_bypass.as_deref()
                == Some("model=gemini-4-carbon effort=low mode=auto bypass=true sys=true mcp=hyprlayer")
            && dont_ask_prompts == 0
            && dont_ask_reply.as_deref() == Some("allowed=reject_once"),
        json!({
            "liveRelaunched": launches_after_live != launches_before_live,
            "stateAcceptEdits": state_accept_edits,
            "stateAuto": state_auto,
            "statePlan": state_plan,
            "rollbackMode": rollback_mode,
            "rollbackError": rollback_error.as_ref().map(|(d, r)| json!({ "detail": d, "raw": r })),
            "rolledBackSessionMode": rolled_back_session_mode,
            "stateAfterRefuse": state_after_refuse,
            "bypassErr": bypass_live_err,
            "afterBypassErrRequested": after_bypass_err.and_then(|(req, _)| req),
            "afterBypassErrMode": after_bypass_err.and_then(|(_, mode)| mode),
            "bypassFlag": bypass_flag,
            "stateBypass": state_bypass,
            "dontAskPrompts": dont_ask_prompts,
            "dontAskReply": dont_ask_reply,
        }),
    );

    j.step("kill and resume uses session/load, suppresses replay duplicates, preserves monotonic thread_tokens, and reapplies model, effort, and mode");
    let before_counts = transcript_counts(&client, &id).await;
    drop(events);
    let stopped_mid = server.shutdown(&client).await;
    let server = Server::start(&sandbox).await;
    let client = server.client();
    announce_targeted(&client).await;
    let (_, _, _, mut events) = client
        .resume_session_stream(id.clone(), None, None, None, None)
        .await
        .expect("resume_session_stream");
    let after_resume_counts = transcript_counts(&client, &id).await;
    send(&mut j, &client, &id, "E2E_STATE", "after-resume-state").await;
    let after_resume_events = recv_until(&mut events, is_turn_done).await;
    let resumed_state = last_assistant_text(&after_resume_events);
    let post_restart_tokens = last_turn_done_tokens(&after_resume_events);
    let saw_session_load = agy_stub::requests(&sandbox).iter().any(|req| {
        req["method"] == "session/load"
            && req["params"]["sessionId"] == "00000000-0000-4000-8000-000000000001"
    });
    j.guard(
        "session/load suppresses replayed transcript duplicates, continues thread_tokens monotonically, and reapplies saved model, effort, and mode",
        stopped_mid.status.success()
            && saw_session_load
            && after_resume_counts == before_counts
            && pre_restart_tokens
                .zip(post_restart_tokens)
                .is_some_and(|(before, after)| before > 0 && after > before)
            && resumed_state.as_deref()
                == Some("model=gemini-4-carbon effort=low mode=accept-edits bypass=false sys=true mcp=hyprlayer"),
        json!({
            "sawSessionLoad": saw_session_load,
            "countsBefore": before_counts,
            "countsAfter": after_resume_counts,
            "threadTokensBefore": pre_restart_tokens,
            "threadTokensAfter": post_restart_tokens,
            "resumedState": resumed_state,
        }),
    );

    j.step("stage limits enforce Validate and Commit via PreToolUse hook and driver defense-in-depth with spaces in paths");
    let plans_dir = thoughts_root.join("shared").join("plans");
    std::fs::create_dir_all(&plans_dir).expect("create thoughts plans dir");
    let thoughts_doc = plans_dir.join("demo plan.md");
    let worktree_readme = Path::new(&worktree_path).join("README.md");

    let (val_session, _, _, mut val_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::Validate,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::Default),
                client_message_id: Some("val-start".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start Validate");
    let val_id = val_session.id.clone();
    j.alias(&val_id, "$S_VALIDATE");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: val_id.clone(),
        },
    )
    .await
    .expect("launch Validate");
    let val_state = last_assistant_text(&recv_until(&mut val_events, is_turn_done).await);
    let val_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let val_bypass_passed = val_launch["bypass"].as_bool() == Some(true)
        || argv_has(&val_launch, "--dangerously-skip-permissions");

    let val_hook_timeout = guard_hook_timeout(&val_launch);
    let (val_hook_read_asks, val_hook_read_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        "E2E_HOOK_TEST read_file README.md",
        "val-hook-read",
    )
    .await;
    let (val_hook_write_asks, val_hook_write_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        "E2E_HOOK_TEST write_file README.md",
        "val-hook-write",
    )
    .await;
    let (val_hook_commit_asks, val_hook_commit_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        "E2E_HOOK_TEST run_command git commit -m nope",
        "val-hook-commit",
    )
    .await;
    let (val_hook_wt_edit_asks, val_hook_wt_edit_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        &format!("E2E_HOOK_TEST edit_file {}", worktree_readme.display()),
        "val-hook-wt-edit",
    )
    .await;
    let val_hook_thoughts_reply = run_asked_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        &format!("E2E_HOOK_TEST edit_file {}", thoughts_doc.display()),
        "val-hook-thoughts-edit",
        true,
    )
    .await;
    let val_hook_unknown_reply = run_asked_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        "E2E_HOOK_TEST custom_unknown_tool arg",
        "val-hook-unknown",
        true,
    )
    .await;
    let val_hook_cmd_reply = run_asked_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        "E2E_HOOK_TEST run_command git status",
        "val-hook-cmd",
        true,
    )
    .await;
    let (val_failopen_write_asks, val_failopen_write_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        "E2E_HOOK_FAIL_OPEN write_file README.md",
        "val-failopen-write",
    )
    .await;
    let val_failopen_commit_reply = run_asked_turn(
        &mut j,
        &client,
        &val_id,
        &mut val_events,
        "E2E_HOOK_FAIL_OPEN run_command git commit -m sneaky",
        "val-failopen-commit",
        false,
    )
    .await;
    j.guard(
        "Validate in Default never passes bypass, uses 30s hook timeout, fails safe on unknown tools, prompts on default-mode allow, and surfaces fail-open shell asks",
        worktree_path.contains(' ')
            && !val_bypass_passed
            && val_hook_timeout == Some(30)
            && val_state
                .as_deref()
                .is_some_and(|s| s.contains("mode=default") && s.contains("bypass=false"))
            && val_hook_read_asks == 0
            && val_hook_read_reply.as_deref() == Some("hook-allowed")
            && val_hook_write_asks == 0
            && val_hook_write_reply
                .as_deref()
                .is_some_and(|r| r.starts_with("hook-denied:"))
            && val_hook_commit_asks == 0
            && val_hook_commit_reply
                .as_deref()
                .is_some_and(|r| r.starts_with("hook-denied:"))
            && val_hook_wt_edit_asks == 0
            && val_hook_wt_edit_reply
                .as_deref()
                .is_some_and(|r| r.starts_with("hook-denied:"))
            && val_hook_thoughts_reply.as_deref() == Some("ask-result: allow")
            && val_hook_unknown_reply.as_deref() == Some("ask-result: allow")
            && val_hook_cmd_reply.as_deref() == Some("ask-result: allow")
            && val_failopen_write_asks == 0
            && val_failopen_write_reply.as_deref() == Some("ask-result: deny")
            && val_failopen_commit_reply.as_deref() == Some("ask-result: deny"),
        json!({
            "worktreeHasSpace": worktree_path.contains(' '),
            "bypassPassed": val_bypass_passed,
            "hookTimeout": val_hook_timeout,
            "state": val_state,
            "hookRead": { "asks": val_hook_read_asks, "reply": val_hook_read_reply },
            "hookWrite": { "asks": val_hook_write_asks, "reply": val_hook_write_reply },
            "hookCommit": { "asks": val_hook_commit_asks, "reply": val_hook_commit_reply },
            "hookWorktreeEdit": { "asks": val_hook_wt_edit_asks, "reply": val_hook_wt_edit_reply },
            "hookThoughtsEdit": val_hook_thoughts_reply,
            "hookUnknownTool": val_hook_unknown_reply,
            "hookRunCommand": val_hook_cmd_reply,
            "failOpenWrite": { "asks": val_failopen_write_asks, "reply": val_failopen_write_reply },
            "failOpenCommit": val_failopen_commit_reply,
        }),
    );

    let (commit_session, _, _, mut commit_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::Commit,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::AcceptEdits),
                client_message_id: Some("commit-start".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start Commit");
    let commit_id = commit_session.id.clone();
    j.alias(&commit_id, "$S_COMMIT");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: commit_id.clone(),
        },
    )
    .await
    .expect("launch Commit");
    let commit_state = last_assistant_text(&recv_until(&mut commit_events, is_turn_done).await);
    let commit_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let commit_bypass_passed = commit_launch["bypass"].as_bool() == Some(true)
        || argv_has(&commit_launch, "--dangerously-skip-permissions");
    let commit_policy_path =
        guard_policy_path(&commit_launch).expect("commit launch guard policy.json");

    let (commit_hook_gh_asks, commit_hook_gh_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        "E2E_HOOK_TEST run_command gh pr create --title test",
        "commit-hook-gh",
    )
    .await;
    let commit_hook_push_reply = run_asked_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        "E2E_HOOK_TEST run_command git push origin main",
        "commit-hook-push",
        true,
    )
    .await;
    let (commit_hook_edit_asks, commit_hook_edit_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        &format!("E2E_HOOK_TEST edit_file {}", worktree_readme.display()),
        "commit-hook-edit-readme",
    )
    .await;
    let commit_hook_mcp_reply = run_asked_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        "E2E_HOOK_TEST call_mcp_tool other/mutate",
        "commit-hook-mcp",
        true,
    )
    .await;
    let (commit_hook_guard_asks, commit_hook_guard_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        &format!("E2E_HOOK_TEST edit_file {}", commit_policy_path.display()),
        "commit-hook-guard-edit",
    )
    .await;
    let commit_hook_exit1_edit_reply = run_asked_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        "E2E_HOOK_EXIT1 edit_file README.md",
        "commit-hook-exit1-edit",
        true,
    )
    .await;
    let (commit_failopen_guard_asks, commit_failopen_guard_reply) = run_no_ask_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        &format!(
            "E2E_HOOK_FAIL_OPEN edit_file {}",
            commit_policy_path.display()
        ),
        "commit-failopen-guard-edit",
    )
    .await;
    let commit_failopen_gh_reply = run_asked_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        "E2E_HOOK_FAIL_OPEN run_command gh pr create --title sneaky",
        "commit-failopen-gh",
        false,
    )
    .await;
    let commit_failopen_push_reply = run_asked_turn(
        &mut j,
        &client,
        &commit_id,
        &mut commit_events,
        "E2E_HOOK_FAIL_OPEN run_command git push origin main",
        "commit-failopen-push",
        true,
    )
    .await;
    j.guard(
        "Commit in AcceptEdits never passes bypass, denies gh and guard-folder edits, applies accept-edits mode on allow, and surfaces fail-open shell asks",
        !commit_bypass_passed
            && commit_state
                .as_deref()
                .is_some_and(|s| s.contains("mode=accept-edits") && s.contains("bypass=false"))
            && commit_hook_gh_asks == 0
            && commit_hook_gh_reply
                .as_deref()
                .is_some_and(|r| r.starts_with("hook-denied:"))
            && commit_hook_push_reply.as_deref() == Some("ask-result: allow")
            && commit_hook_edit_asks == 0
            && commit_hook_edit_reply.as_deref() == Some("hook-allowed")
            && commit_hook_mcp_reply.as_deref() == Some("ask-result: allow")
            && commit_hook_guard_asks == 0
            && commit_hook_guard_reply.as_deref()
                == Some("hook-denied: Cannot modify Hyprlayer's guard configuration")
            && commit_hook_exit1_edit_reply.as_deref() == Some("ask-result: allow")
            && commit_failopen_guard_asks == 0
            && commit_failopen_guard_reply.as_deref() == Some("ask-result: deny")
            && commit_failopen_gh_reply.as_deref() == Some("ask-result: deny")
            && commit_failopen_push_reply.as_deref() == Some("ask-result: allow"),
        json!({
            "bypassPassed": commit_bypass_passed,
            "state": commit_state,
            "hookGh": { "asks": commit_hook_gh_asks, "reply": commit_hook_gh_reply },
            "hookPush": commit_hook_push_reply,
            "hookWorkspaceEdit": { "asks": commit_hook_edit_asks, "reply": commit_hook_edit_reply },
            "hookMcpTool": commit_hook_mcp_reply,
            "hookGuardEdit": { "asks": commit_hook_guard_asks, "reply": commit_hook_guard_reply },
            "hookExit1Edit": commit_hook_exit1_edit_reply,
            "failOpenGuardEdit": { "asks": commit_failopen_guard_asks, "reply": commit_failopen_guard_reply },
            "failOpenGh": commit_failopen_gh_reply,
            "failOpenPush": commit_failopen_push_reply,
        }),
    );

    j.step(
        "an agent started in bypass keeps it in Validate and Commit, and each stage's limits hold",
    );
    let (val_bypass_id, mut val_bypass_events) =
        start_in_bypass(&mut j, &client, &ws, Stage::Validate, "$S_VALIDATE_BYPASS").await;
    let val_bypass_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let val_bypass_guard =
        guard_policy_path(&val_bypass_launch).expect("bypass Validate guard policy.json");
    let edit_thoughts = format!("E2E_HOOK_TEST edit_file {}", thoughts_doc.display());
    let edit_worktree = format!("E2E_HOOK_TEST edit_file {}", worktree_readme.display());
    let val_shell_on_guard = format!(
        "E2E_HOOK_TEST run_command rm '{}'",
        val_bypass_guard.display()
    );
    let val_ran = stage_turns(
        &mut j,
        &client,
        &val_bypass_id,
        &mut val_bypass_events,
        &[
            ("read", "E2E_HOOK_TEST read_file README.md"),
            ("shell", "E2E_HOOK_TEST run_command git show HEAD"),
            (
                "compoundShell",
                "E2E_HOOK_TEST run_command git status && git diff | head",
            ),
            (
                "shellAfterHookCrash",
                "E2E_HOOK_EXIT1 run_command git status",
            ),
            ("unknownTool", "E2E_HOOK_TEST custom_unknown_tool arg"),
            (
                "messagesItsLead",
                "E2E_HOOK_TEST call_mcp_tool hyprlayer/message_agent",
            ),
            ("thoughtsEdit", &edit_thoughts),
        ],
    )
    .await;
    let val_refused = stage_turns(
        &mut j,
        &client,
        &val_bypass_id,
        &mut val_bypass_events,
        &[
            ("write", "E2E_HOOK_TEST write_file README.md"),
            ("worktreeEdit", &edit_worktree),
            ("workflow", "E2E_HOOK_TEST run_workflow review"),
            ("commit", "E2E_HOOK_TEST run_command git commit -m nope"),
            ("push", "E2E_HOOK_TEST run_command git push"),
            (
                "compoundPush",
                "E2E_HOOK_TEST run_command git status && git push",
            ),
            (
                "nestedCommit",
                "E2E_HOOK_TEST run_command sh -c 'git commit -m nope'",
            ),
            ("envPush", "E2E_HOOK_TEST run_command env git push"),
            (
                "commitAfterHookCrash",
                "E2E_HOOK_EXIT1 run_command git commit -m nope",
            ),
            (
                "pushWithoutHook",
                "E2E_HOOK_FAIL_OPEN run_command env git push",
            ),
            (
                "writeWithoutHook",
                "E2E_HOOK_FAIL_OPEN write_file README.md",
            ),
            ("notebookEdit", "E2E_HOOK_TEST notebook_edit demo.ipynb"),
            ("pushTypedIntoTask", "E2E_HOOK_TEST manage_task git push"),
            ("shellOnGuardFolder", &val_shell_on_guard),
        ],
    )
    .await;
    send(
        &mut j,
        &client,
        &val_bypass_id,
        "E2E_MODE_FLIP",
        "val-bypass-flip",
    )
    .await;
    recv_until(&mut val_bypass_events, is_turn_done).await;
    let val_bypass_shown = shown_mode(&client, &val_bypass_id).await;
    j.guard(
        "Validate in bypass runs shell commands, reads and other tools with no ask, refuses what the stage denies with or without its hook, and still shows bypass",
        !argv_has(&val_bypass_launch, "--dangerously-skip-permissions")
            && val_ran.iter().all(TurnSeen::ran)
            && val_refused.iter().all(TurnSeen::refused)
            && val_bypass_shown == Some(PermissionMode::BypassPermissions),
        json!({
            "skipFlag": argv_has(&val_bypass_launch, "--dangerously-skip-permissions"),
            "ran": turns_json(&val_ran),
            "refused": turns_json(&val_refused),
            "shownMode": val_bypass_shown,
        }),
    );

    let switch_live_err = j
        .call(
            &client,
            Request::SetSessionPermissionMode {
                session_id: val_bypass_id.clone(),
                mode: Some(PermissionMode::Default),
            },
        )
        .await
        .err()
        .map(|e| e.message);
    let mut switched = Vec::new();
    for (name, mode) in [
        ("shellInDefault", PermissionMode::Default),
        ("shellBackInBypass", PermissionMode::BypassPermissions),
    ] {
        drop(val_bypass_events);
        (_, _, _, val_bypass_events) = client
            .restart_session_stream(val_bypass_id.clone(), None, None, Some(mode))
            .await
            .expect("restart Validate in another mode");
        let turns = stage_turns(
            &mut j,
            &client,
            &val_bypass_id,
            &mut val_bypass_events,
            &[(name, "E2E_HOOK_TEST run_command git status")],
        )
        .await;
        switched.push((
            mode,
            shown_mode(&client, &val_bypass_id).await,
            turns[0].asks,
        ));
    }
    j.guard(
        "leaving bypass in Validate asks again and returning to it stops the asks, each through a restart as in other stages",
        switch_live_err
            .as_deref()
            .is_some_and(|m| m.contains("requires restarting Antigravity"))
            && switched
                == [
                    (PermissionMode::Default, Some(PermissionMode::Default), 1),
                    (
                        PermissionMode::BypassPermissions,
                        Some(PermissionMode::BypassPermissions),
                        0,
                    ),
                ],
        json!({ "liveError": switch_live_err, "switched": switched }),
    );

    send(
        &mut j,
        &client,
        &val_bypass_id,
        "E2E_HOOK_FAIL_OPEN run_command git push E2E_SLOW_RESULT",
        "guard-refusal",
    )
    .await;
    let guard_refused = recv_until(&mut val_bypass_events, is_tool_result).await;
    send(
        &mut j,
        &client,
        &val_bypass_id,
        "after the guard",
        "after-guard",
    )
    .await;
    let guard_done = recv_until(&mut val_bypass_events, is_turn_done).await;
    let after_guard = agy_stub::prompts(&sandbox).pop().unwrap_or_default();

    send(
        &mut j,
        &client,
        &val_id,
        "E2E_HOOK_FAIL_OPEN run_command git status E2E_SLOW_RESULT",
        "person-refusal",
    )
    .await;
    let person_asked = recv_until(&mut val_events, is_permission_ask).await;
    j.call(
        &client,
        Request::RespondPermission {
            session_id: val_id.clone(),
            request_id: find_permission_ask(&person_asked)
                .map(|(request_id, _, _)| request_id)
                .unwrap_or_default(),
            allow: false,
            message: Some("read the plan first".into()),
        },
    )
    .await
    .expect("respond_permission deny");
    recv_until(&mut val_events, is_tool_result).await;
    send(&mut j, &client, &val_id, "after the person", "after-person").await;
    let person_done = recv_until(&mut val_events, is_turn_done).await;
    let after_person = agy_stub::prompts(&sandbox).pop().unwrap_or_default();
    j.guard(
        "a message sent after a refusal and before agy ends the prompt says once who refused the call",
        count_permission_asks(&guard_refused) == 0
            && guard_done.last().is_some_and(is_turn_done)
            && after_guard
                == "Hyprlayer denied the previous tool call: git push is disabled in Validate\n\nafter the guard"
            && person_done.last().is_some_and(is_turn_done)
            && after_person
                == "The user denied the previous tool call with this feedback: read the plan first\n\nafter the person",
        json!({ "afterGuard": after_guard, "afterPerson": after_person }),
    );

    let prompts_before = agy_stub::prompts(&sandbox).len();
    send(
        &mut j,
        &client,
        &val_bypass_id,
        "E2E_NAMELESS_THEN_PUSH",
        "person-then-guard",
    )
    .await;
    let nameless_asked = recv_until(&mut val_bypass_events, is_permission_ask).await;
    j.call(
        &client,
        Request::RespondPermission {
            session_id: val_bypass_id.clone(),
            request_id: find_permission_ask(&nameless_asked)
                .map(|(request_id, _, _)| request_id)
                .unwrap_or_default(),
            allow: false,
            message: Some("read the plan first".into()),
        },
    )
    .await
    .expect("respond_permission deny");
    let both_refused = recv_until(&mut val_bypass_events, is_turn_done).await;
    let told_after_both: Vec<String> = agy_stub::prompts(&sandbox).split_off(prompts_before + 1);
    j.guard(
        "a guard refusal after a person's denial keeps the person's feedback",
        count_permission_asks(&nameless_asked) == 1
            && count_permission_asks(&both_refused) == 0
            && both_refused.last().is_some_and(is_turn_done)
            && told_after_both
                == ["The user denied the previous tool call with this feedback: read the plan first"],
        json!({ "told": told_after_both }),
    );

    let told_before = denials_told(&sandbox);
    send(
        &mut j,
        &client,
        &val_bypass_id,
        "E2E_KEEPS_TRYING run_command git push",
        "val-bypass-keeps-trying",
    )
    .await;
    let kept_trying = recv_until(&mut val_bypass_events, |e| {
        is_permission_ask(e) || is_turn_done(e)
    })
    .await;
    let after_giving_up = quiet(&mut val_bypass_events).await;
    let told = denials_told(&sandbox) - told_before;
    j.guard(
        "an agent that keeps trying a refused call is told why a few times, then its turn ends once",
        told == 5
            && count_permission_asks(&kept_trying) == 0
            && kept_trying.last().is_some_and(is_turn_done)
            && after_giving_up.is_empty(),
        json!({ "told": told, "eventsAfter": after_giving_up.len() }),
    );

    let (commit_bypass_id, mut commit_bypass_events) =
        start_in_bypass(&mut j, &client, &ws, Stage::Commit, "$S_COMMIT_BYPASS").await;
    let commit_bypass_launch = agy_stub::launches(&sandbox).pop().unwrap_or_default();
    let commit_bypass_guard =
        guard_policy_path(&commit_bypass_launch).expect("bypass Commit guard policy.json");
    let commit_edit_guard = format!("E2E_HOOK_TEST edit_file {}", commit_bypass_guard.display());
    let commit_ran = stage_turns(
        &mut j,
        &client,
        &commit_bypass_id,
        &mut commit_bypass_events,
        &[
            ("commit", "E2E_HOOK_TEST run_command git commit -m yes"),
            ("push", "E2E_HOOK_TEST run_command git push origin main"),
            ("worktreeEdit", &edit_worktree),
            ("mcpTool", "E2E_HOOK_TEST call_mcp_tool other/mutate"),
            ("editAfterHookCrash", "E2E_HOOK_EXIT1 edit_file README.md"),
        ],
    )
    .await;
    let commit_refused = stage_turns(
        &mut j,
        &client,
        &commit_bypass_id,
        &mut commit_bypass_events,
        &[
            ("gh", "E2E_HOOK_TEST run_command gh pr create --title test"),
            (
                "nestedGh",
                "E2E_HOOK_TEST run_command git status; sh -c 'gh pr create'",
            ),
            (
                "ghWithoutHook",
                "E2E_HOOK_FAIL_OPEN run_command gh pr create",
            ),
            ("workflow", "E2E_HOOK_TEST run_workflow review"),
            ("guardEdit", &commit_edit_guard),
        ],
    )
    .await;
    send(
        &mut j,
        &client,
        &commit_bypass_id,
        "E2E_MODE_FLIP",
        "commit-bypass-flip",
    )
    .await;
    recv_until(&mut commit_bypass_events, is_turn_done).await;
    let commit_bypass_shown = shown_mode(&client, &commit_bypass_id).await;
    j.guard(
        "Commit in bypass commits, pushes and edits with no ask, refuses gh, workflows and the guard's own files, and still shows bypass",
        !argv_has(&commit_bypass_launch, "--dangerously-skip-permissions")
            && commit_ran.iter().all(TurnSeen::ran)
            && commit_refused.iter().all(TurnSeen::refused)
            && commit_bypass_shown == Some(PermissionMode::BypassPermissions),
        json!({
            "skipFlag": argv_has(&commit_bypass_launch, "--dangerously-skip-permissions"),
            "ran": turns_json(&commit_ran),
            "refused": turns_json(&commit_refused),
            "shownMode": commit_bypass_shown,
        }),
    );

    j.step("a message sent while agy writes lands below the whole reply, ahead of its answer");
    let (writer, _prompt, _stream_id, mut writing) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "hello".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                client_message_id: Some("writer-hello".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    let wid = writer.id.clone();
    j.alias(&wid, "$S_WRITER");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: wid.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    recv_until(&mut writing, is_turn_done).await;
    let whole = "reply: One, two, three, four.";
    let cases = [
        (
            "one message",
            "E2E_WRITING one",
            vec!["lemons"],
            End::Release,
            vec![
                whole,
                "sent: lemons",
                "thinking: Now the message.",
                "reply: steered: lemons",
                "turn: completed",
            ],
        ),
        (
            "two messages, as a background command ends",
            "E2E_WRITING E2E_BACKGROUND two",
            vec!["limes", "plums"],
            End::Release,
            vec![
                whole,
                "sent: limes",
                "sent: plums",
                "thinking: Now the message.",
                "reply: steered: limes; plums",
                "turn: completed",
            ],
        ),
        (
            "no message, as a background command ends beside a refused one",
            "E2E_WRITING E2E_BACKGROUND three",
            vec!["E2E_INTERNAL_ERROR"],
            End::Release,
            vec!["handed back", whole, "turn: completed"],
        ),
        (
            "a message, then Stop",
            "E2E_WRITING four",
            vec!["pears"],
            End::Stop,
            vec!["reply: One, two, thr", "sent: pears", "turn: cancelled"],
        ),
        (
            "a message, then a kill",
            "E2E_WRITING five",
            vec!["figs"],
            End::Kill,
            vec!["reply: One, two, thr", "sent: figs", "exited"],
        ),
    ];
    for (what, asked, messages, end, expected) in cases {
        send(&mut j, &client, &wid, asked, asked).await;
        recv_until(&mut writing, is_partial("One, tw")).await;
        for (message, more) in messages.iter().zip(["o, thr", "ee, fo"]) {
            send(&mut j, &client, &wid, message, message).await;
            recv_until(&mut writing, is_partial(more)).await;
        }
        let reached = agy_stub::prompts(&sandbox)
            .ends_with(&messages.iter().map(|m| m.to_string()).collect::<Vec<_>>());
        match end {
            End::Release => agy_stub::release_writing(&sandbox),
            End::Stop => client
                .interrupt_session(wid.clone())
                .await
                .expect("interrupt_session"),
            End::Kill => client
                .kill_session(wid.clone())
                .await
                .expect("kill_session"),
        }
        recv_until(&mut writing, |e| {
            matches!(
                e,
                SessionEvent::TurnDone { .. } | SessionEvent::Exited { .. }
            )
        })
        .await;
        let logged = logged_after(&client, &wid, asked).await;
        j.guard(
            &format!("{what}: it reaches agy at once, and the log has no part of a reply cut off"),
            reached && logged == expected,
            json!({ "reachedAgyMidReply": reached, "logged": logged }),
        );
    }

    j.step("one-shot title generation succeeds via AgyDriver and cleans up its conversation");
    let mut settings = client.get_app_settings().await.expect("get_app_settings");
    settings.tab_titles.enabled = true;
    settings.tab_titles.model = Some("antigravity:gemini-4-carbon".into());
    client
        .set_app_settings(settings)
        .await
        .expect("enable antigravity tab_titles");
    let (title_session, _, _, mut title_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_STATE fix the login redirect bug".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                client_message_id: Some("title-gen-1".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start title session");
    let title_id = title_session.id.clone();
    j.alias(&title_id, "$S_TITLE");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: title_id.clone(),
        },
    )
    .await
    .expect("launch title session");
    recv_until(&mut title_events, is_turn_done).await;
    let generated_title = wait_for_title(&client, &ws, &title_id, "Fix Login Redirect").await;
    let title_provider_sid = agy_stub::requests(&sandbox).into_iter().find_map(|req| {
        (req["method"] == "session/prompt"
            && req["params"]["prompt"][0]["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("Name the coding request")))
        .then(|| req["params"]["sessionId"].as_str().map(str::to_string))
        .flatten()
    });
    let cleaned_ids = agy_stub::cleaned(&sandbox);
    let only_one_shot_cleaned = title_provider_sid.as_deref().is_some_and(|sid| {
        cleaned_ids == [sid.to_string()]
            && !agy_stub::control_dir(&sandbox)
                .join("sessions")
                .join(format!("{sid}.json"))
                .exists()
    });
    j.guard(
        "suggest_title generates Fix Login Redirect via one-shot AgyDriver and cleans up only its own conversation",
        generated_title.as_deref() == Some("Fix Login Redirect")
            && title_provider_sid.is_some()
            && only_one_shot_cleaned,
        json!({
            "generatedTitle": generated_title,
            "sawTitlePrompt": title_provider_sid.is_some(),
            "cleanedCount": cleaned_ids.len(),
            "onlyOneShotCleaned": only_one_shot_cleaned,
        }),
    );

    j.step("pre-0.11 wire client without antigravity_harness filters Antigravity from bootstrap, sessions, active sessions, and binaries");
    let modern_bootstrap = client.get_bootstrap().await.expect("modern bootstrap");
    let modern_sessions = client
        .list_sessions(ws.clone())
        .await
        .expect("modern list_sessions");
    let modern_active = client
        .list_active_sessions()
        .await
        .expect("modern list_active_sessions");
    let modern_binaries = client
        .redetect_binaries()
        .await
        .expect("modern redetect_binaries");
    let modern_counts = json!({
        "bootstrapHasAgy": modern_bootstrap
            .binaries
            .iter()
            .any(|b| b.kind == BinaryKind::Antigravity),
        "bootstrapHasAgyPath": modern_bootstrap
            .settings
            .providers
            .antigravity
            .binary_path
            .is_some(),
        "bootstrapOverrideHasAgy": modern_bootstrap
            .settings
            .binary_overrides
            .contains_key(&BinaryKind::Antigravity),
        "sessionsAgy": modern_sessions
            .iter()
            .filter(|s| s.harness == Harness::Antigravity)
            .count(),
        "activeAgy": modern_active
            .iter()
            .filter(|a| a.session.harness == Harness::Antigravity)
            .count(),
        "binariesHasAgy": modern_binaries
            .iter()
            .any(|b| b.kind == BinaryKind::Antigravity),
    });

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

    let old_bootstrap = raw_call(
        &mut reader,
        &mut writer,
        1,
        json!({ "get_bootstrap": {} }),
        "get_bootstrap",
    )
    .await;
    let old_sessions = raw_call(
        &mut reader,
        &mut writer,
        2,
        json!({ "list_sessions": { "workstream_id": ws } }),
        "list_sessions",
    )
    .await;
    let old_active = raw_call(
        &mut reader,
        &mut writer,
        3,
        json!({ "list_active_sessions": {} }),
        "list_active_sessions",
    )
    .await;
    let old_binaries = raw_call(
        &mut reader,
        &mut writer,
        4,
        json!({ "redetect_binaries": {} }),
        "redetect_binaries",
    )
    .await;

    let old_bootstrap_has_agy = old_bootstrap["binaries"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|b| b["kind"] == "antigravity"));
    let old_bootstrap_override_has_agy = old_bootstrap["settings"]["binaryOverrides"]
        .as_object()
        .is_some_and(|obj| obj.contains_key("antigravity"));
    let old_sessions_agy = old_sessions
        .as_array()
        .map(|arr| arr.iter().filter(|s| s["harness"] == "antigravity").count())
        .unwrap_or(usize::MAX);
    let old_active_agy = old_active
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|a| a["session"]["harness"] == "antigravity")
                .count()
        })
        .unwrap_or(usize::MAX);
    let old_binaries_has_agy = old_binaries
        .as_array()
        .is_some_and(|arr| arr.iter().any(|b| b["kind"] == "antigravity"));

    j.guard(
        "pre-0.11 wire client sees zero Antigravity entries while modern client sees all of them",
        modern_counts["bootstrapHasAgy"] == json!(true)
            && modern_counts["bootstrapHasAgyPath"] == json!(true)
            && modern_counts["bootstrapOverrideHasAgy"] == json!(false)
            && modern_counts["sessionsAgy"] == json!(7)
            && modern_counts["activeAgy"].as_u64().is_some_and(|n| n >= 1)
            && modern_counts["binariesHasAgy"] == json!(true)
            && !old_bootstrap_has_agy
            && !old_bootstrap_override_has_agy
            && old_sessions_agy == 0
            && old_active_agy == 0
            && !old_binaries_has_agy,
        json!({
            "modern": modern_counts,
            "legacy": {
                "bootstrapHasAgy": old_bootstrap_has_agy,
                "bootstrapOverrideHasAgy": old_bootstrap_override_has_agy,
                "sessionsAgy": old_sessions_agy,
                "activeAgy": old_active_agy,
                "binariesHasAgy": old_binaries_has_agy,
            }
        }),
    );

    j.step("settings file stays compatible with older servers");
    let settings_path = sandbox.app_config.join("settings.json");
    let agy_bin_path = modern_bootstrap
        .settings
        .providers
        .antigravity
        .binary_path
        .clone()
        .expect("antigravity binary_path");
    let _ = client
        .set_binary_override(BinaryKind::Antigravity, Some(agy_bin_path.clone()))
        .await
        .expect("set_binary_override antigravity");
    let mut bad_lead = client.get_app_settings().await.expect("get_app_settings");
    let keep_root = sandbox.home.join("kept-worktrees").display().to_string();
    bad_lead.worktree_root = Some(keep_root.clone());
    if let Some(lead) = bad_lead.agent_control.lead.as_mut() {
        lead.harness = Some(Harness::Opencode);
    }
    let stripped = client
        .set_app_settings(bad_lead.clone())
        .await
        .expect("set_app_settings opencode");
    if let Some(lead) = bad_lead.agent_control.lead.as_mut() {
        lead.harness = Some(Harness::Antigravity);
    }
    let saved = client
        .set_app_settings(bad_lead)
        .await
        .expect("set_app_settings antigravity");
    let on_disk = sandbox.read_json(&settings_path);
    let disk_has_override_key = on_disk["binaryOverrides"]
        .as_object()
        .is_some_and(|obj| obj.contains_key("antigravity"));
    let disk_has_binary_path =
        on_disk["providers"]["antigravity"]["binaryPath"] == json!(agy_bin_path);
    let lead_harness_filtered = stripped
        .agent_control
        .lead
        .as_ref()
        .is_some_and(|l| l.harness.is_none())
        && saved
            .agent_control
            .lead
            .as_ref()
            .is_some_and(|l| l.harness == Some(Harness::Antigravity));
    let disk_lead_clean = on_disk["agentControl"]["lead"]["harness"].is_null()
        && on_disk["agentControl"]["lead"]["projectHarnesses"]
            .as_object()
            .is_some_and(|m| m.is_empty())
        && on_disk["agentControl"]["lead"]["engine"] == json!("antigravity");

    drop(events);
    drop(val_events);
    drop(commit_events);
    drop(val_bypass_events);
    drop(commit_bypass_events);
    drop(title_events);
    drop(reader);
    drop(writer);
    let stopped_first = server.shutdown(&client).await;

    let mut legacy_json = sandbox.read_json(&settings_path);
    legacy_json["providers"]["antigravity"]
        .as_object_mut()
        .expect("antigravity object")
        .remove("binaryPath");
    legacy_json["binaryOverrides"]["antigravity"] = json!(agy_bin_path);
    legacy_json["binaryOverrides"]["futureTool"] = json!("/opt/tools/future");
    std::fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&legacy_json).expect("encode legacy settings"),
    )
    .expect("write legacy settings");

    let server2 = Server::start(&sandbox).await;
    let client2 = server2.client();
    let migrated = client2
        .get_app_settings()
        .await
        .expect("get_app_settings after migration");
    let migrated_disk = sandbox.read_json(&settings_path);
    let unreadable_files = std::fs::read_dir(&sandbox.app_config)
        .expect("read app_config")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".unreadable-"))
        .count();
    let migrated_ok = migrated.worktree_root.as_deref() == Some(keep_root.as_str())
        && migrated.providers.antigravity.binary_path.as_deref() == Some(agy_bin_path.as_str())
        && !migrated
            .binary_overrides
            .contains_key(&BinaryKind::Antigravity)
        && migrated_disk["binaryOverrides"]
            .as_object()
            .is_some_and(|m| !m.contains_key("antigravity") && !m.contains_key("futureTool"))
        && unreadable_files == 0;
    j.guard(
        "antigravity override stays out of binaryOverrides, Lead fields keep Antigravity off legacy keys and strip unsupported harnesses, and legacy/unknown keys migrate cleanly",
        stopped_first.status.success()
            && !disk_has_override_key
            && disk_has_binary_path
            && lead_harness_filtered
            && disk_lead_clean
            && migrated_ok,
        json!({
            "diskHasOverrideKey": disk_has_override_key,
            "diskHasBinaryPath": disk_has_binary_path,
            "leadHarnessFiltered": lead_harness_filtered,
            "diskLeadClean": disk_lead_clean,
            "migratedOk": migrated_ok,
            "unreadableFiles": unreadable_files,
        }),
    );

    j.step("shutdown");
    let stopped = server2.shutdown(&client2).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );

    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_stopped_request() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let agy_bin = agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("antigravity_stopped_request", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let mut client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "Agy stopped").await;
    let ws = text(&view, "/item/id");
    let mut seen = Wire::default();

    j.step("a normal turn, a message that joins it and a denied ask carry no note");
    let (session, _, _, mut events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "hello".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                client_message_id: Some("hello".into()),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    let id = session.id.clone();
    j.alias(&id, "$S");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    recv_until(&mut events, is_turn_done).await;
    send(&mut j, &client, &id, "E2E_STEER_HOLD", "hold").await;
    recv_until(&mut events, is_partial("counting...")).await;
    ask(&mut j, &client, &mut events, &id, "joins it").await;
    run_asked_turn(
        &mut j,
        &client,
        &id,
        &mut events,
        "E2E_ASK_DENY",
        "deny",
        false,
    )
    .await;
    ask(&mut j, &client, &mut events, &id, "after the denial").await;
    seen.expect(
        &mut j,
        &sandbox,
        "every prompt is the person's text alone",
        &[
            "hello",
            "E2E_STEER_HOLD",
            "joins it",
            "E2E_ASK_DENY",
            "after the denial",
        ],
        &[],
    );

    j.step("Stop: agy's own command stays a command, and the next prompt, a skill, carries the note once");
    stop(&mut j, &client, &mut events, &id, "one").await;
    let usage = ask(&mut j, &client, &mut events, &id, "/usage").await;
    ask(&mut j, &client, &mut events, &id, "/marker beta").await;
    ask(&mut j, &client, &mut events, &id, "third message").await;
    j.guard(
        "agy answers /usage itself",
        usage.as_deref() == Some("usage-report"),
        json!({ "reply": usage }),
    );
    seen.expect(
        &mut j,
        &sandbox,
        "the note goes ahead of the first prompt the model reads, and of no later one",
        &[
            "E2E_COMMAND_RUNNING one",
            "/usage",
            "NOTE | /marker beta",
            "third message",
        ],
        &[],
    );

    j.step("Stop, /compact, and a message that joins it");
    stop(&mut j, &client, &mut events, &id, "two").await;
    send(&mut j, &client, &id, "/compact keep names", "compact").await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    send(
        &mut j,
        &client,
        &id,
        "joins the compaction",
        "joins-compact",
    )
    .await;
    let joined = eventually(IO, || {
        agy_stub::prompts(&sandbox)
            .last()
            .is_some_and(|t| t == "joins the compaction")
    })
    .await;
    agy_stub::release_command(&sandbox);
    recv_until(&mut events, is_turn_done).await;
    j.guard("the message joins the compaction", joined, json!(joined));
    seen.expect(
        &mut j,
        &sandbox,
        "/compact goes alone, and the message that joins it carries the note",
        &[
            "E2E_COMMAND_RUNNING two",
            "/compact keep names",
            "NOTE | joins the compaction",
        ],
        &[],
    );

    j.step("a command name agy hands to the model: more lines after it, or a line break");
    stop(&mut j, &client, &mut events, &id, "lines").await;
    ask(&mut j, &client, &mut events, &id, "/compact\nkeep names").await;
    stop(&mut j, &client, &mut events, &id, "break").await;
    ask(&mut j, &client, &mut events, &id, "/usage\n").await;
    seen.expect(
        &mut j,
        &sandbox,
        "both carry the note, as any message does",
        &[
            "E2E_COMMAND_RUNNING lines",
            "NOTE | /compact\nkeep names",
            "E2E_COMMAND_RUNNING break",
            "NOTE | /usage\n",
        ],
        &[],
    );

    j.step("two Stops in a row");
    stop(&mut j, &client, &mut events, &id, "three").await;
    stop(&mut j, &client, &mut events, &id, "four").await;
    ask(&mut j, &client, &mut events, &id, "after two stops").await;
    ask(&mut j, &client, &mut events, &id, "and one more").await;
    seen.expect(
        &mut j,
        &sandbox,
        "one note covers both, and neither runs",
        &[
            "E2E_COMMAND_RUNNING three",
            "NOTE | E2E_COMMAND_RUNNING four",
            "NOTE | after two stops",
            "and one more",
        ],
        &[],
    );

    j.step("agy refuses the prompt that carried the note, and it is sent again");
    stop(&mut j, &client, &mut events, &id, "five").await;
    ask(&mut j, &client, &mut events, &id, "E2E_INTERNAL_ERROR").await;
    ask(&mut j, &client, &mut events, &id, "sent again").await;
    ask(&mut j, &client, &mut events, &id, "after the resend").await;
    seen.expect(
        &mut j,
        &sandbox,
        "the note goes with it until agy takes one",
        &[
            "E2E_COMMAND_RUNNING five",
            "NOTE | E2E_INTERNAL_ERROR",
            "NOTE | sent again",
            "after the resend",
        ],
        &[],
    );

    j.step("two messages after a Stop, before agy shows it took the first");
    stop(&mut j, &client, &mut events, &id, "six").await;
    send(&mut j, &client, &id, "E2E_SILENT E2E_LATE_ERROR", "silent").await;
    send(&mut j, &client, &id, "right behind it", "behind").await;
    tokio::time::sleep(QUIET).await;
    let held = agy_stub::prompts(&sandbox)
        .last()
        .is_some_and(|t| t == "E2E_SILENT E2E_LATE_ERROR");
    agy_stub::release_command(&sandbox);
    recv_until(&mut events, is_turn_done).await;
    recv_until(&mut events, is_turn_done).await;
    j.guard(
        "the second waits until agy answers for the first",
        held,
        json!({ "held": held }),
    );
    seen.expect(
        &mut j,
        &sandbox,
        "the second carries the note the refused one did not deliver",
        &[
            "E2E_COMMAND_RUNNING six",
            "NOTE | E2E_SILENT E2E_LATE_ERROR",
            "NOTE | right behind it",
        ],
        &[],
    );

    j.step("agy goes: killed mid-turn, and killed idle after a Stop");
    send(&mut j, &client, &id, "E2E_COMMAND_RUNNING seven", "seven").await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    events = kill_and_resume(&client, events, &id).await;
    ask(&mut j, &client, &mut events, &id, "after the kill").await;
    stop(&mut j, &client, &mut events, &id, "eight").await;
    events = kill_and_resume(&client, events, &id).await;
    ask(&mut j, &client, &mut events, &id, "after the idle kill").await;
    events = kill_and_resume(&client, events, &id).await;
    ask(&mut j, &client, &mut events, &id, "nothing owed").await;
    seen.expect(
        &mut j,
        &sandbox,
        "the resumed conversation still owes the note, once",
        &[
            "E2E_COMMAND_RUNNING seven",
            "NOTE | after the kill",
            "E2E_COMMAND_RUNNING eight",
            "NOTE | after the idle kill",
            "nothing owed",
        ],
        &[],
    );

    j.step("the server restarts after a Stop, before the next message");
    stop(&mut j, &client, &mut events, &id, "nine").await;
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    let mut events = resume(&client, &id).await;
    ask(&mut j, &client, &mut events, &id, "after the restart").await;
    seen.expect(
        &mut j,
        &sandbox,
        "the note is still owed",
        &["E2E_COMMAND_RUNNING nine", "NOTE | after the restart"],
        &[],
    );

    j.step("the server stops mid-turn and nobody pressed Stop: its restart message carries the work on");
    send(&mut j, &client, &id, "E2E_COMMAND_RUNNING ten", "ten").await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    wake(&mut j, &client, &sandbox).await;
    let idle = self::idle(&client, &ws, &id).await;
    let mut events = resume(&client, &id).await;
    ask(&mut j, &client, &mut events, &id, "after the wake").await;
    j.guard("the woken turn ends", idle, json!(idle));
    seen.expect(
        &mut j,
        &sandbox,
        "neither the restart message nor the one after it says the person stopped anything",
        &["E2E_COMMAND_RUNNING ten", "WAKE", "after the wake"],
        &[("E2E_COMMAND_RUNNING ten", "WAKE")],
    );

    j.step("Stop, then a server restart during /compact: the Stop wins");
    stop(&mut j, &client, &mut events, &id, "eleven").await;
    send(&mut j, &client, &id, "/compact", "compact-cut").await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    wake(&mut j, &client, &sandbox).await;
    let idle = self::idle(&client, &ws, &id).await;
    let mut events = resume(&client, &id).await;
    j.guard("the woken turn ends", idle, json!(idle));
    seen.expect(
        &mut j,
        &sandbox,
        "the restart message carries the note",
        &["E2E_COMMAND_RUNNING eleven", "/compact", "NOTE | WAKE"],
        &[],
    );

    j.step("a relaunch cuts a turn: a typed message carries the note, and can ask to carry on");
    for (n, next) in [
        ("twelve", "carry on please"),
        ("thirteen", "something else"),
    ] {
        let asked = format!("E2E_COMMAND_RUNNING {n}");
        send(&mut j, &client, &id, &asked, n).await;
        recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
        drop(events);
        events = client
            .restart_session_stream(id.clone(), None, None, None)
            .await
            .expect("restart_session")
            .3;
        ask(&mut j, &client, &mut events, &id, next).await;
    }
    seen.expect(
        &mut j,
        &sandbox,
        "only the message that asks for it carries the cut request on",
        &[
            "E2E_COMMAND_RUNNING twelve",
            "NOTE | carry on please",
            "E2E_COMMAND_RUNNING thirteen",
            "NOTE | something else",
        ],
        &[("E2E_COMMAND_RUNNING twelve", "carry on please")],
    );

    j.step("Stop, then a relaunch before agy answers it");
    let asked = "E2E_COMMAND_RUNNING E2E_HANG";
    send(&mut j, &client, &id, asked, "fourteen").await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    client
        .interrupt_session(id.clone())
        .await
        .expect("interrupt_session");
    drop(events);
    events = client
        .restart_session_stream(id.clone(), None, None, None)
        .await
        .expect("restart_session")
        .3;
    let logged = logged_after(&client, &id, asked).await;
    ask(&mut j, &client, &mut events, &id, "after the relaunch").await;
    j.guard(
        "the relaunch logs no turn end agy never gave",
        logged.is_empty(),
        json!({ "log": logged }),
    );
    seen.expect(
        &mut j,
        &sandbox,
        "the next message carries the note",
        &[asked, "NOTE | after the relaunch"],
        &[],
    );

    j.step("Stop, then a server restart before agy answers it");
    let asked = "E2E_COMMAND_RUNNING E2E_HANG fifteen";
    hang(&mut j, &client, &mut events, &id, asked).await;
    let before = wakes(&sandbox).len();
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    set_overlay(&mut j, &client).await;
    eventually(IO, || wakes(&sandbox).len() > before).await;
    let checked = wakes(&sandbox).pop();
    let mut events = resume(&client, &id).await;
    ask(&mut j, &client, &mut events, &id, "after a silent restart").await;
    j.guard(
        "the restart wakes no chat for it",
        checked.as_deref() == Some("woke 0 of 1 session(s) the last server stopped"),
        json!({ "log": checked }),
    );
    seen.expect(
        &mut j,
        &sandbox,
        "nothing asks agy to carry on, and the next message carries the note",
        &[asked, "NOTE | after a silent restart"],
        &[],
    );

    j.step("the server stops while a message waits behind one that carries the note");
    stop(&mut j, &client, &mut events, &id, "sixteen").await;
    send(&mut j, &client, &id, "E2E_SILENT ahead", "ahead").await;
    send(&mut j, &client, &id, "never sent", "never-sent").await;
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    let handed_back = handed_back(&client, &id, "E2E_SILENT ahead").await;
    wake(&mut j, &client, &sandbox).await;
    let idle = self::idle(&client, &ws, &id).await;
    j.guard(
        "the log hands it back to whoever sent it",
        idle && handed_back == ["never-sent"],
        json!({ "idle": idle, "handedBack": handed_back }),
    );
    seen.expect(
        &mut j,
        &sandbox,
        "agy never got it",
        &[
            "E2E_COMMAND_RUNNING sixteen",
            "NOTE | E2E_SILENT ahead",
            "NOTE | WAKE",
        ],
        &[],
    );

    j.step("nobody sees the note");
    let log = client
        .get_session_log(id.clone())
        .await
        .expect("get_session_log");
    let turns = client
        .list_session_turns(id.clone(), LogCursor::Tail, 500)
        .await
        .expect("list_session_turns");
    let sessions = client
        .list_sessions(ws.clone())
        .await
        .expect("list_sessions");
    let sent = agy_stub::prompts(&sandbox).len();
    let mentions = [
        serde_json::to_string(&log),
        serde_json::to_string(&turns),
        serde_json::to_string(&sessions),
    ]
    .map(|shown| shown.expect("encode").contains(NOTE_OPENS));
    let replayed = agy_stub::requests(&sandbox)
        .iter()
        .filter(|req| req["method"] == "session/load")
        .count();
    let counted = transcript_counts(&client, &id).await;
    j.guard(
        "the log, the turns page and the session list hold no word of it, over every resume that replays it",
        mentions == [false; 3] && counted["users"] == json!(sent) && replayed == 11,
        json!({ "mentions": mentions, "users": counted["users"], "prompts": sent, "loads": replayed }),
    );

    j.step("rewind over a Stop agy has not answered");
    let rewound = started(
        &mut j,
        &client,
        &ws,
        Harness::Antigravity,
        "before the rewind",
    )
    .await;
    let mut events = resume(&client, &rewound).await;
    let asked = "E2E_COMMAND_RUNNING E2E_HANG rewound";
    hang(&mut j, &client, &mut events, &rewound, asked).await;
    drop(events);
    let mut events = client
        .rewind_session_stream(rewound.clone(), 2, None)
        .await
        .expect("rewind_session")
        .3;
    ask(&mut j, &client, &mut events, &rewound, "after the rewind").await;
    let logged = logged_after(&client, &rewound, "before the rewind").await;
    j.guard(
        "the log goes from the rewind to the next message",
        logged
            == [
                "reply: echo: before the rewind",
                "turn: completed",
                "sent: after the rewind",
                "reply: echo: after the rewind",
                "turn: completed",
            ],
        json!({ "log": logged }),
    );
    seen.expect(
        &mut j,
        &sandbox,
        "the message carries the note",
        &["before the rewind", asked, "NOTE | after the rewind"],
        &[],
    );
    drop(events);

    j.step("a Stop pressed just as agy finishes does not block a later restart wake");
    let late_stop = started(
        &mut j,
        &client,
        &ws,
        Harness::Antigravity,
        "before late stop",
    )
    .await;
    let mut events = resume(&client, &late_stop).await;
    seen.skip(&sandbox);
    hang(
        &mut j,
        &client,
        &mut events,
        &late_stop,
        "E2E_COMMAND_RUNNING E2E_LATE_CANCEL late-stop",
    )
    .await;
    send(
        &mut j,
        &client,
        &late_stop,
        "E2E_COMMAND_RUNNING after-late-stop",
        "after-late-stop",
    )
    .await;
    recv_until(&mut events, |e| {
        matches!(e, SessionEvent::UserMessage { text, .. } if text == "E2E_COMMAND_RUNNING after-late-stop")
    })
    .await;
    let before_wakes = wakes(&sandbox).len();
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    set_overlay(&mut j, &client).await;
    eventually(IO, || wakes(&sandbox).len() > before_wakes).await;
    let checked = wakes(&sandbox).pop();
    let woke_one = checked
        .as_deref()
        .is_some_and(|line| line.starts_with("woke 1 of "));
    if woke_one {
        self::idle(&client, &ws, &late_stop).await;
    }
    let woke_prompt = agy_stub::prompts(&sandbox)
        .split_off(seen.prompts)
        .iter()
        .any(|t| t.starts_with("[from hyprlayer]\n\nhyprlayer restarted"));
    j.guard(
        "the restart wakes the session whose next message joined after the late Stop",
        woke_one && woke_prompt,
        json!({ "log": checked, "wokePrompt": woke_prompt }),
    );

    j.step("a Lead messages an agy it started, whose request the person stopped, and the chat is relaunched");
    set_level(&mut j, &client, AgentControlLevel::Full).await;
    let lead = started(&mut j, &client, &ws, Harness::Claude, "E2E_START").await;
    let mut mcp = connect_mcp(&sandbox, &lead).await;
    let lead_env = agent_env(&sandbox, &lead);
    let lead_token_before = env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN").to_string();
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "hello", "title": "Agy", "harness": "antigravity" }),
        )
        .await;
    let child = serde_json::from_str::<Value>(&tool_text(&spawned))
        .map(|v| text(&v, "/sessionId"))
        .expect("spawn_agent names the session");
    let mut events = resume(&client, &child).await;
    answers(&client, &ws, &child, "hello").await;
    for (n, asked, sent_first) in [
        ("one", "E2E_COMMAND_RUNNING E2E_HANG child one", false),
        ("two", "E2E_ASK_ALLOW E2E_HANG child two", true),
        ("three", "E2E_COMMAND_RUNNING E2E_HANG child three", false),
    ] {
        seen.skip(&sandbox);
        send(&mut j, &client, &child, asked, n).await;
        recv_until(&mut events, |e| {
            matches!(
                e,
                SessionEvent::ToolUse { .. } | SessionEvent::PermissionAsk { .. }
            )
        })
        .await;
        let follow = format!("E2E_FOLLOW {n}");
        let message = json!({ "session_id": child, "text": follow });
        if sent_first {
            mcp.call("message_agent", message.clone()).await;
        }
        client
            .interrupt_session(child.clone())
            .await
            .expect("interrupt_session");
        if !sent_first {
            mcp.call("message_agent", message).await;
        }
        drop(events);
        events = if n == "three" {
            (server, client) = restart(&sandbox, server, &client).await;
            set_overlay(&mut j, &client).await;
            answers(&client, &ws, &child, &follow).await;
            resume(&client, &child).await
        } else {
            client
                .restart_session_stream(child.clone(), None, None, None)
                .await
                .expect("restart_session")
                .3
        };
        let answers = answers(&client, &ws, &child, &follow).await;
        let told = log_texts(&client, &lead)
            .await
            .iter()
            .any(|text| text.contains("was not delivered") && text.contains(&follow));
        let last = agy_stub::prompt_blocks(&sandbox).pop().unwrap_or_default();
        let noted = last.len() == 2 && last[0] == agy_stub::STOP_NOTE && last[1].contains(&follow);
        let ran = agy_stub::carried_out(&sandbox).split_off(seen.carried_out);
        let woken = agy_stub::prompts(&sandbox)
            .split_off(seen.prompts)
            .iter()
            .any(|t| t.starts_with("[from hyprlayer]\n\nhyprlayer restarted"));
        j.guard(
            &format!("message {n} is answered once, with the note ahead of it"),
            answers == 1 && !told && noted && ran.is_empty() && !woken,
            json!({ "answers": answers, "senderToldItIsLost": told, "noted": noted, "stoppedRequestsRun": ran, "askedToCarryOn": woken }),
        );
    }
    drop(events);

    j.step("a failed rewind relaunch puts back the Stops it cleared");
    let mut mcp = connect_mcp_after(&sandbox, &lead, &lead_token_before).await;
    let spawned = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "before failed rewind", "title": "RewindFail", "harness": "antigravity" }),
        )
        .await;
    let rf_child = serde_json::from_str::<Value>(&tool_text(&spawned))
        .map(|v| text(&v, "/sessionId"))
        .expect("spawn_agent names the session");
    answers(&client, &ws, &rf_child, "before failed rewind").await;
    let mut events = resume(&client, &rf_child).await;
    seen.skip(&sandbox);
    hang(
        &mut j,
        &client,
        &mut events,
        &rf_child,
        "E2E_COMMAND_RUNNING E2E_HANG rewind-fail",
    )
    .await;
    drop(events);
    let missing_agy = sandbox.root.join("missing-agy").display().to_string();
    client
        .set_binary_override(BinaryKind::Antigravity, Some(missing_agy))
        .await
        .expect("break agy binary override");
    let rewind_failed = client
        .rewind_session_stream(rf_child.clone(), 2, None)
        .await
        .is_err();
    client
        .set_binary_override(BinaryKind::Antigravity, Some(agy_bin.display().to_string()))
        .await
        .expect("restore agy binary override");
    let follow = "E2E_AFTER_FAILED_REWIND";
    mcp.call(
        "message_agent",
        json!({ "session_id": rf_child, "text": follow }),
    )
    .await;
    let answered = answers(&client, &ws, &rf_child, follow).await;
    let last = agy_stub::prompt_blocks(&sandbox).pop().unwrap_or_default();
    let noted = last.len() == 2 && last[0] == agy_stub::STOP_NOTE && last[1].contains(follow);
    let ran = agy_stub::carried_out(&sandbox).split_off(seen.carried_out);
    j.guard(
        "the failed rewind keeps the Stop, so a later agent message carries the note and never runs the stopped request",
        rewind_failed && answered == 1 && noted && ran.is_empty(),
        json!({ "rewindFailed": rewind_failed, "answers": answered, "noted": noted, "stoppedRequestsRun": ran }),
    );

    j.step("stopping a goal records a stop so a restart does not resume that work");
    let spawned_goal = mcp
        .call(
            "spawn_agent",
            json!({ "prompt": "before goal", "title": "GoalAgy", "harness": "antigravity" }),
        )
        .await;
    let goal_sid = serde_json::from_str::<Value>(&tool_text(&spawned_goal))
        .map(|v| text(&v, "/sessionId"))
        .expect("spawn_agent names the goal session");
    answers(&client, &ws, &goal_sid, "before goal").await;
    let mut events = resume(&client, &goal_sid).await;
    seen.skip(&sandbox);
    let cancels_before = agy_stub::requests(&sandbox)
        .iter()
        .filter(|req| req["method"] == "session/cancel")
        .count();
    let goal_started = j
        .call(
            &client,
            Request::StartGoal {
                request: StartGoalRequest {
                    target: GoalTarget::Session {
                        session_id: goal_sid.clone(),
                    },
                    spec: GoalSpec {
                        condition: "goal stops cleanly".into(),
                        work_prompt: "E2E_COMMAND_RUNNING E2E_HANG goal-work".into(),
                        source: GoalSource::Composer,
                        source_ref: None,
                        source_phase: None,
                        checks: vec![GoalCheck::Evaluator { model: None }],
                        limits: GoalLimits {
                            max_iterations: 2,
                            max_cost_usd: None,
                            max_tokens: Some(1_000_000),
                            max_active_secs: 300,
                        },
                    },
                },
            },
        )
        .await
        .expect("start_goal");
    let goal: Goal = serde_json::from_value(goal_started).expect("start_goal returns a goal");
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    j.call(
        &client,
        Request::StopGoal {
            goal_id: goal.id.clone(),
        },
    )
    .await
    .expect("stop_goal");
    eventually(IO, || {
        agy_stub::requests(&sandbox)
            .iter()
            .filter(|req| req["method"] == "session/cancel")
            .count()
            > cancels_before
    })
    .await;
    let lead_env = agent_env(&sandbox, &lead);
    let lead_token_before_goal = env_var(&lead_env, "HYPRLAYER_AGENT_TOKEN").to_string();
    let before_wakes = wakes(&sandbox).len();
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    set_overlay(&mut j, &client).await;
    eventually(IO, || wakes(&sandbox).len() > before_wakes).await;
    let checked = wakes(&sandbox).pop();
    let woke_goal = agy_stub::prompts(&sandbox)
        .split_off(seen.prompts)
        .iter()
        .any(|t| t.starts_with("[from hyprlayer]\n\nhyprlayer restarted"));
    let _lead_events = resume(&client, &lead).await;
    let mut mcp = connect_mcp_after(&sandbox, &lead, &lead_token_before_goal).await;
    let goal_follow = "E2E_AFTER_STOPPED_GOAL";
    mcp.call(
        "message_agent",
        json!({ "session_id": goal_sid, "text": goal_follow }),
    )
    .await;
    let goal_answered = answers(&client, &ws, &goal_sid, goal_follow).await;
    let last = agy_stub::prompt_blocks(&sandbox).pop().unwrap_or_default();
    let noted = last.len() == 2 && last[0] == agy_stub::STOP_NOTE && last[1].contains(goal_follow);
    let ran = agy_stub::carried_out(&sandbox).split_off(seen.carried_out);
    j.guard(
        "stopping a goal records the Stop so restart does not wake it and a later agent message carries the note",
        checked
            .as_deref()
            .is_some_and(|line| line.starts_with("woke 0 of "))
            && !woke_goal
            && goal_answered == 1
            && noted
            && ran.is_empty(),
        json!({ "log": checked, "wokeGoal": woke_goal, "answers": goal_answered, "noted": noted, "stoppedRequestsRun": ran }),
    );
    drop(_lead_events);

    j.step("after a restart, the Lead is told when a stopped child stayed stopped");
    self::idle(&client, &ws, &lead).await;
    let mut events = resume(&client, &child).await;
    send(
        &mut j,
        &client,
        &child,
        "E2E_COMMAND_RUNNING E2E_HANG child-stopped",
        "child-stopped",
    )
    .await;
    recv_until(&mut events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    mcp.call("stop_agent", json!({ "session_id": child })).await;
    seen.skip(&sandbox);
    let before_wakes = wakes(&sandbox).len();
    drop(events);
    (server, client) = restart(&sandbox, server, &client).await;
    set_overlay(&mut j, &client).await;
    eventually(IO, || wakes(&sandbox).len() > before_wakes).await;
    let checked = wakes(&sandbox).pop();
    let child_not_woken = agy_stub::prompts(&sandbox)
        .split_off(seen.prompts)
        .is_empty();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    let mut lead_told = false;
    while tokio::time::Instant::now() < deadline {
        if log_texts(&client, &lead)
            .await
            .iter()
            .any(|t| t.contains("was stopped, not resumed") && t.contains(&child))
        {
            lead_told = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    j.guard(
        "the stopped child is not resumed and the Lead is told it was stopped, not resumed",
        checked
            .as_deref()
            .is_some_and(|line| line.starts_with("woke 0 of "))
            && child_not_woken
            && lead_told,
        json!({ "log": checked, "childNotWoken": child_not_woken, "leadTold": lead_told }),
    );

    j.step("when both the Lead and its child were stopped, a restart leaves the Lead stopped");
    self::idle(&client, &ws, &lead).await;
    let mut lead_events = resume(&client, &lead).await;
    goal_stub::control_for(&sandbox, &lead, "slow", "");
    send(&mut j, &client, &lead, "E2E_STOP_LEAD", "stop-lead").await;
    recv_until(
        &mut lead_events,
        |e| matches!(e, SessionEvent::AssistantText { text, .. } if text == "working"),
    )
    .await;
    client
        .interrupt_session(lead.clone())
        .await
        .expect("interrupt lead");
    let lead_done = recv_until(&mut lead_events, is_turn_done).await;
    let lead_cut = lead_done.iter().any(|e| {
        matches!(
            e,
            SessionEvent::TurnDone {
                cut_by: Some(_),
                ..
            }
        )
    });
    drop(lead_events);
    goal_stub::control_for(&sandbox, &lead, "slow", "0");
    let mut child_events = resume(&client, &child).await;
    hang(
        &mut j,
        &client,
        &mut child_events,
        &child,
        "E2E_COMMAND_RUNNING E2E_HANG both-stopped",
    )
    .await;
    drop(child_events);
    let notices_before = log_texts(&client, &lead)
        .await
        .iter()
        .filter(|t| t.contains("was stopped, not resumed"))
        .count();
    seen.skip(&sandbox);
    let before_wakes = wakes(&sandbox).len();
    (server, client) = restart(&sandbox, server, &client).await;
    set_overlay(&mut j, &client).await;
    eventually(IO, || wakes(&sandbox).len() > before_wakes).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let checked = wakes(&sandbox).pop();
    let child_not_woken = agy_stub::prompts(&sandbox)
        .split_off(seen.prompts)
        .is_empty();
    let lead_live = client
        .list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|s| s.session.id == lead);
    let notices_after = log_texts(&client, &lead)
        .await
        .iter()
        .filter(|t| t.contains("was stopped, not resumed"))
        .count();
    j.guard(
        "neither the stopped child nor the stopped Lead is woken after the restart",
        lead_cut
            && checked
                .as_deref()
                .is_some_and(|line| line.starts_with("woke 0 of "))
            && child_not_woken
            && !lead_live
            && notices_after == notices_before,
        json!({
            "leadCut": lead_cut,
            "log": checked,
            "childNotWoken": child_not_woken,
            "leadLive": lead_live,
            "newNotices": notices_after - notices_before,
        }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}

const NOTE_OPENS: &str = "The user stopped the previous request";

#[derive(Default)]
struct Wire {
    prompts: usize,
    carried_out: usize,
}

impl Wire {
    fn skip(&mut self, sandbox: &Sandbox) {
        self.prompts = agy_stub::prompts(sandbox).len();
        self.carried_out = agy_stub::carried_out(sandbox).len();
    }

    fn expect(
        &mut self,
        j: &mut Journey,
        sandbox: &Sandbox,
        guard: &str,
        prompts: &[&str],
        carried_out: &[(&str, &str)],
    ) {
        let named = |text: &str| match text {
            agy_stub::STOP_NOTE => "NOTE".to_string(),
            wake if wake.starts_with("[from hyprlayer]") => "WAKE".to_string(),
            text => text.to_string(),
        };
        let sent: Vec<String> = agy_stub::prompt_blocks(sandbox)
            .split_off(self.prompts)
            .iter()
            .map(|blocks| {
                blocks
                    .iter()
                    .map(|b| named(b))
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .collect();
        let ran: Vec<(String, String)> = agy_stub::carried_out(sandbox)
            .split_off(self.carried_out)
            .iter()
            .map(|row| (text(row, "/stopped"), named(&text(row, "/by"))))
            .collect();
        self.prompts += sent.len();
        self.carried_out += ran.len();
        j.guard(
            guard,
            sent == prompts
                && ran
                    .iter()
                    .map(|(stopped, by)| (stopped.as_str(), by.as_str()))
                    .eq(carried_out.iter().copied()),
            json!({ "sent": sent, "stoppedRequestsRun": ran }),
        );
    }
}

async fn ask(
    j: &mut Journey,
    client: &RpcClient,
    events: &mut EventStream<SessionEvent>,
    id: &str,
    text: &str,
) -> Option<String> {
    send(j, client, id, text, text).await;
    last_assistant_text(&recv_until(events, is_turn_done).await)
}

async fn stop(
    j: &mut Journey,
    client: &RpcClient,
    events: &mut EventStream<SessionEvent>,
    id: &str,
    n: &str,
) {
    send(j, client, id, &format!("E2E_COMMAND_RUNNING {n}"), n).await;
    recv_until(events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    client
        .interrupt_session(id.to_string())
        .await
        .expect("interrupt_session");
    recv_until(events, is_turn_done).await;
}

async fn resume(client: &RpcClient, id: &str) -> EventStream<SessionEvent> {
    client
        .resume_session_stream(id.to_string(), None, None, None, None)
        .await
        .expect("resume_session")
        .3
}

async fn kill_and_resume(
    client: &RpcClient,
    mut events: EventStream<SessionEvent>,
    id: &str,
) -> EventStream<SessionEvent> {
    client
        .kill_session(id.to_string())
        .await
        .expect("kill_session");
    recv_until(&mut events, |e| matches!(e, SessionEvent::Exited { .. })).await;
    resume(client, id).await
}

async fn restart(
    sandbox: &Sandbox,
    server: Server,
    client: &RpcClient,
) -> (Server, std::sync::Arc<RpcClient>) {
    server.shutdown(client).await;
    let server = Server::start(sandbox).await;
    let client = server.client();
    (server, client)
}

async fn hang(
    j: &mut Journey,
    client: &RpcClient,
    events: &mut EventStream<SessionEvent>,
    id: &str,
    asked: &str,
) {
    send(j, client, id, asked, asked).await;
    recv_until(events, |e| matches!(e, SessionEvent::ToolUse { .. })).await;
    client
        .interrupt_session(id.to_string())
        .await
        .expect("interrupt_session");
}

async fn started(
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    harness: Harness,
    asked: &str,
) -> String {
    let (session, _, _, mut events) = client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            asked.into(),
            vec![],
            StreamStartOpts {
                harness: Some(harness),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.call(
        client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    recv_until(&mut events, is_turn_done).await;
    session.id
}

async fn connect_mcp(sandbox: &Sandbox, id: &str) -> McpDriver {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    let mut mcp = McpDriver::start(&agent_env(sandbox, id), false);
    mcp.initialize("2025-06-18").await;
    mcp
}

async fn connect_mcp_after(sandbox: &Sandbox, id: &str, previous_token: &str) -> McpDriver {
    eventually(IO, || {
        let env = agent_env(sandbox, id);
        let token = env_var(&env, "HYPRLAYER_AGENT_TOKEN");
        !token.is_empty() && token != previous_token
    })
    .await;
    let mut mcp = McpDriver::start(&agent_env(sandbox, id), false);
    mcp.initialize("2025-06-18").await;
    mcp
}

fn wakes(sandbox: &Sandbox) -> Vec<String> {
    std::fs::read_dir(&sandbox.logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| std::fs::read_to_string(file.path()).ok())
        .flat_map(|log| {
            log.lines()
                .filter_map(|line| line.find("woke ").map(|at| line[at..].to_string()))
                .collect::<Vec<_>>()
        })
        .collect()
}

async fn answers(client: &RpcClient, ws: &str, id: &str, asked: &str) -> usize {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if replies_to(client, id, asked).await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(QUIET).await;
    idle(client, ws, id).await;
    replies_to(client, id, asked).await
}

async fn replies_to(client: &RpcClient, id: &str, asked: &str) -> usize {
    log_texts(client, id)
        .await
        .iter()
        .filter(|text| text.starts_with("echo: ") && text.contains(asked))
        .count()
}

async fn log_texts(client: &RpcClient, id: &str) -> Vec<String> {
    client
        .get_session_log(id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .filter_map(|row| match row.event {
            SessionEvent::UserMessage { text, .. } | SessionEvent::AssistantText { text, .. } => {
                Some(text)
            }
            _ => None,
        })
        .collect()
}

async fn handed_back(client: &RpcClient, id: &str, after: &str) -> Vec<String> {
    client
        .get_session_log(id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .map(|row| row.event)
        .skip_while(|e| !matches!(e, SessionEvent::UserMessage { text, .. } if text == after))
        .filter_map(|e| match e {
            SessionEvent::CommandLifecycle {
                command_uuid,
                state,
                ..
            } if state == "cancelled" => Some(command_uuid),
            _ => None,
        })
        .collect()
}

async fn wake(j: &mut Journey, client: &RpcClient, sandbox: &Sandbox) {
    let before = agy_stub::prompts(sandbox).len();
    set_overlay(j, client).await;
    eventually(IO, || agy_stub::prompts(sandbox).len() > before).await;
}

async fn set_overlay(j: &mut Journey, client: &RpcClient) {
    j.call(
        client,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("LANG".to_string(), "C.UTF-8".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
}

async fn idle(client: &RpcClient, ws: &str, id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let working = client
            .list_sessions(ws.to_string())
            .await
            .expect("list_sessions")
            .into_iter()
            .any(|s| s.id == id && s.working);
        if !working {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

enum End {
    Release,
    Stop,
    Kill,
}

fn is_partial(part: &str) -> impl Fn(&SessionEvent) -> bool + '_ {
    move |e| matches!(e, SessionEvent::PartialText { text, .. } if text == part)
}

async fn logged_after(client: &RpcClient, id: &str, asked: &str) -> Vec<String> {
    client
        .get_session_log(id.to_string())
        .await
        .expect("get_session_log")
        .into_iter()
        .map(|row| row.event)
        .skip_while(|e| !matches!(e, SessionEvent::UserMessage { text, .. } if text == asked))
        .skip(1)
        .filter_map(|e| match e {
            SessionEvent::UserMessage { text, .. } => Some(format!("sent: {text}")),
            SessionEvent::Thinking { text, .. } => Some(format!("thinking: {text}")),
            SessionEvent::AssistantText { text, .. } => Some(format!("reply: {text}")),
            SessionEvent::CommandLifecycle { .. } => Some("handed back".into()),
            SessionEvent::TurnDone { turn_status, .. } => {
                Some(format!("turn: {}", turn_status.unwrap_or_default()))
            }
            SessionEvent::Exited { .. } => Some("exited".into()),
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

async fn send(j: &mut Journey, client: &RpcClient, session_id: &str, text: &str, cmid: &str) {
    j.call(
        client,
        Request::SendUserMessage {
            session_id: session_id.to_string(),
            text: text.into(),
            attached_docs: vec![],
            prompt_name: None,
            client_message_id: Some(cmid.into()),
            base_rev: None,
        },
    )
    .await
    .expect("send_user_message");
}

struct TurnSeen {
    name: String,
    asks: usize,
    reply: Option<String>,
}

impl TurnSeen {
    fn ran(&self) -> bool {
        self.asks == 0
            && matches!(
                self.reply.as_deref(),
                Some("hook-allowed" | "ask-result: allow")
            )
    }

    fn refused(&self) -> bool {
        self.asks == 0
            && self.reply.as_deref().is_some_and(|r| {
                r.starts_with("hook-denied:")
                    || r.starts_with("echo: Hyprlayer denied the previous tool call:")
            })
    }
}

fn denials_told(sandbox: &Sandbox) -> usize {
    agy_stub::prompts(sandbox)
        .iter()
        .filter(|prompt| prompt.starts_with("Hyprlayer denied the previous tool call:"))
        .count()
}

fn turns_json(turns: &[TurnSeen]) -> Value {
    turns
        .iter()
        .map(|turn| {
            (
                turn.name.clone(),
                json!({ "asks": turn.asks, "reply": turn.reply }),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

async fn start_in_bypass(
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    stage: Stage,
    alias: &str,
) -> (String, EventStream<SessionEvent>) {
    let (session, _, _, mut events) = client
        .start_stage_session_stream(
            ws.to_string(),
            stage,
            "E2E_STATE".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Antigravity),
                permission_mode: Some(PermissionMode::BypassPermissions),
                client_message_id: Some(format!("{alias}-start")),
                ..Default::default()
            },
        )
        .await
        .expect("start a stage in bypass");
    j.alias(&session.id, alias);
    j.call(
        client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch a stage in bypass");
    recv_until(&mut events, is_turn_done).await;
    (session.id, events)
}

async fn stage_turns(
    j: &mut Journey,
    client: &RpcClient,
    session_id: &str,
    events: &mut EventStream<SessionEvent>,
    turns: &[(&str, &str)],
) -> Vec<TurnSeen> {
    let mut seen_turns = Vec::new();
    for (name, prompt) in turns {
        send(j, client, session_id, prompt, &format!("stage-{name}")).await;
        let mut seen = recv_until(events, |e| is_permission_ask(e) || is_turn_done(e)).await;
        if let Some((request_id, _, _)) = find_permission_ask(&seen) {
            j.call(
                client,
                Request::RespondPermission {
                    session_id: session_id.to_string(),
                    request_id,
                    allow: false,
                    message: None,
                },
            )
            .await
            .expect("respond_permission");
            seen.extend(recv_until(events, is_turn_done).await);
        }
        seen_turns.push(TurnSeen {
            name: name.to_string(),
            asks: count_permission_asks(&seen),
            reply: last_assistant_text(&seen),
        });
    }
    seen_turns
}

async fn shown_mode(client: &RpcClient, session_id: &str) -> Option<PermissionMode> {
    client
        .list_active_sessions()
        .await
        .expect("list_active_sessions")
        .into_iter()
        .find(|a| a.session.id == session_id)
        .and_then(|a| a.session.permission_mode)
}

async fn run_no_ask_turn(
    j: &mut Journey,
    client: &RpcClient,
    session_id: &str,
    events: &mut EventStream<SessionEvent>,
    prompt: &str,
    cmid: &str,
) -> (usize, Option<String>) {
    send(j, client, session_id, prompt, cmid).await;
    let seen = recv_until(events, is_turn_done).await;
    (count_permission_asks(&seen), last_assistant_text(&seen))
}

async fn run_asked_turn(
    j: &mut Journey,
    client: &RpcClient,
    session_id: &str,
    events: &mut EventStream<SessionEvent>,
    prompt: &str,
    cmid: &str,
    allow: bool,
) -> Option<String> {
    send(j, client, session_id, prompt, cmid).await;
    let open = recv_until(events, is_permission_ask).await;
    let req_id = find_permission_ask(&open)?.0;
    j.call(
        client,
        Request::RespondPermission {
            session_id: session_id.to_string(),
            request_id: req_id,
            allow,
            message: None,
        },
    )
    .await
    .expect("respond_permission");
    let done = recv_until(events, is_turn_done).await;
    last_assistant_text(&done)
}

async fn wait_for_title(
    client: &RpcClient,
    ws: &str,
    session_id: &str,
    expected: &str,
) -> Option<String> {
    let mut found = None;
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let sessions = client
            .list_sessions(ws.to_string())
            .await
            .expect("list_sessions");
        found = sessions
            .into_iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.title);
        if found.as_deref() == Some(expected) {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    found
}

async fn transcript_counts(client: &RpcClient, session_id: &str) -> Value {
    let log = client
        .get_session_log(session_id.to_string())
        .await
        .expect("get_session_log");
    let users = log
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::UserMessage { .. }))
        .count();
    let assistants = log
        .iter()
        .filter(|e| matches!(e.event, SessionEvent::AssistantText { .. }))
        .count();
    json!({ "users": users, "assistants": assistants })
}

async fn open_asks(client: &RpcClient, id: &str) -> Vec<String> {
    let page = client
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

fn argv_has(launch: &Value, flag: &str) -> bool {
    launch["argv"]
        .as_array()
        .is_some_and(|args| args.iter().any(|arg| arg.as_str() == Some(flag)))
}

fn guard_policy_path(launch: &Value) -> Option<std::path::PathBuf> {
    launch["addDirs"].as_array()?.iter().find_map(|dir| {
        let candidate = Path::new(dir.as_str()?).join(".agents").join("policy.json");
        candidate.is_file().then_some(candidate)
    })
}

fn guard_hook_timeout(launch: &Value) -> Option<u64> {
    let hooks_path = launch["addDirs"].as_array()?.iter().find_map(|dir| {
        let candidate = Path::new(dir.as_str()?).join(".agents").join("hooks.json");
        candidate.is_file().then_some(candidate)
    })?;
    let raw = std::fs::read_to_string(hooks_path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    parsed
        .pointer("/hyprlayer/PreToolUse/0/hooks/0/timeout")
        .and_then(Value::as_u64)
}

fn is_turn_done(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::TurnDone { .. })
}

fn is_tool_result(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::ToolResult { .. })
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

fn find_permission_ask(events: &[SessionEvent]) -> Option<(String, String, String)> {
    events.iter().find_map(|e| match e {
        SessionEvent::PermissionAsk {
            request_id,
            tool_name,
            input,
            ..
        } => Some((request_id.clone(), tool_name.clone(), input.clone())),
        _ => None,
    })
}

fn last_assistant_text(events: &[SessionEvent]) -> Option<String> {
    events.iter().rev().find_map(|e| match e {
        SessionEvent::AssistantText { text, .. } => Some(text.clone()),
        _ => None,
    })
}

fn last_turn_done_tokens(events: &[SessionEvent]) -> Option<u32> {
    events.iter().rev().find_map(|e| match e {
        SessionEvent::TurnDone { thread_tokens, .. } => *thread_tokens,
        _ => None,
    })
}

fn last_turn_done_status(events: &[SessionEvent]) -> Option<String> {
    events.iter().rev().find_map(|e| match e {
        SessionEvent::TurnDone { turn_status, .. } => turn_status.clone(),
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
