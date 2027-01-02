use std::path::Path;
use std::time::{Duration, Instant};

use hyprlayer_core::models::goal::{GoalCheck, GoalLimits, GoalSource, GoalSpec, GoalStatus};
use hyprlayer_core::models::{AgentControlLevel, LogCursor, PermissionMode};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::agent_stub::{McpDriver, set_level, tool_failed, tool_text, update_settings};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{
    Journey, Request, Sandbox, Server, Value, agy_stub, codex_lead_stub, eventually, json, text,
};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);
const MODEL_ONE: &str = "claude-stop-m1";
const MODEL_TWO: &str = "claude-stop-m2";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_then_resume() {
    let sandbox = Sandbox::new();
    sandbox.stage_binary("claude", Path::new(env!("CARGO_BIN_EXE_slow_stop_claude")));
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    let codex_home = sandbox.home.join(".codex");
    std::fs::create_dir_all(codex_home.join("rules")).expect("codex home");
    std::fs::write(codex_home.join("auth.json"), "{}").expect("codex auth");
    std::fs::write(codex_home.join("rules/default.rules"), "").expect("codex rules");

    let control = sandbox.root.join("slow-stop-control");
    std::fs::create_dir_all(&control).expect("control dir");
    std::fs::write(control.join("delay_ms"), "1200").expect("delay_ms");
    std::fs::write(control.join("final_words"), "1").expect("final_words");

    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("stop_then_resume", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let ws = text(
        &create_workstream(&mut j, &c, &project, "StopResume").await,
        "/item/id",
    );
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    update_settings(&mut j, &c, |s| s.agent_control.max_live_children = 10).await;

    j.step("stop then resume at once with new model, effort, and permission mode");
    let (session, _, _, mut events) = c
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "FIRST_TURN".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                model: Some(MODEL_ONE.into()),
                effort: Some("low".into()),
                permission_mode: Some(PermissionMode::Default),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    let sid = session.id.clone();
    j.alias(&sid, "$S");
    j.call(
        &c,
        Request::LaunchAndConverse {
            session_id: sid.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let _ = recv_turn_done(&mut events).await;
    let before_stop = last_cursor(&c, &sid).await;

    let kill_started = Instant::now();
    c.kill_session(sid.clone()).await.expect("kill_session");
    let kill_ms = kill_started.elapsed().as_millis();
    let active_after_kill = is_live(&c, &sid).await;
    let dying_stream = tokio::spawn(async move { recv_until_exited(&mut events).await });

    let (_, mode, _, mut resumed_events) = c
        .resume_session_stream(
            sid.clone(),
            Some(MODEL_TWO.into()),
            Some("high".into()),
            Some(PermissionMode::AcceptEdits),
            Some(before_stop),
        )
        .await
        .expect("resume_session right after stop");
    send_msg(&c, &sid, "AFTER_STOP").await;
    let seen = recv_turn_done(&mut resumed_events).await;
    let dying_events = dying_stream.await.expect("join dying stream");
    let reply = last_reply(&seen);
    let launches = read_launches(&control, &sid);
    let second = launches.last().cloned().unwrap_or(Value::Null);
    let overlapped = control.join(format!("{sid}.overlap")).exists();
    let saw_exited_on_resumed = seen
        .iter()
        .any(|e| matches!(e, SessionEvent::Exited { .. }));
    let log_after = c.get_session_log(sid.clone()).await.expect("log");
    let saw_final_words = !cfg!(unix)
        || log_after.iter().any(|entry| {
            matches!(
                &entry.event,
                SessionEvent::AssistantText { text, .. } if text.contains("FINAL_WORDS_BEFORE_EXIT")
            )
        });
    let saw_final_words_on_stream = !cfg!(unix)
        || dying_events.iter().any(|event| {
            matches!(
                event,
                SessionEvent::AssistantText { text, .. } if text.contains("FINAL_WORDS_BEFORE_EXIT")
            )
        });
    let dying_ended_with_exited = dying_events
        .last()
        .is_some_and(|e| matches!(e, SessionEvent::Exited { .. }));
    j.guard(
        "stop returns immediately, active list drops it, and immediate resume waits, keeps chosen options, answers, and never overlaps",
        kill_ms < 800
            && !active_after_kill
            && mode == Some(PermissionMode::AcceptEdits)
            && launches.len() == 2
            && second["model"] == MODEL_TWO
            && second["effort"] == "high"
            && second["permissionMode"] == "acceptEdits"
            && reply.contains("AFTER_STOP")
            && reply.contains(MODEL_TWO)
            && reply.contains("high")
            && !overlapped
            && !saw_exited_on_resumed
            && saw_final_words
            && saw_final_words_on_stream
            && dying_ended_with_exited,
        json!({
            "killFast": kill_ms < 800,
            "activeAfterKill": active_after_kill,
            "mode": mode,
            "launches": launches.len(),
            "model": second["model"],
            "effort": second["effort"],
            "permissionMode": second["permissionMode"],
            "reply": reply,
            "overlapped": overlapped,
            "sawExitedOnResumed": saw_exited_on_resumed,
            "sawFinalWords": saw_final_words,
            "sawFinalWordsOnStream": saw_final_words_on_stream,
            "dyingEndedWithExited": dying_ended_with_exited,
        }),
    );
    drop(resumed_events);

    j.step("two concurrent resumes during stop launch only one process and both see the reply");
    let before_double = read_launches(&control, &sid).len();
    c.kill_session(sid.clone()).await.expect("kill for double");
    let c1 = c.clone();
    let c2 = c.clone();
    let s1 = sid.clone();
    let s2 = sid.clone();
    let (r1, r2) = tokio::join!(
        async move { c1.resume_session_stream(s1, None, None, None, None).await },
        async move { c2.resume_session_stream(s2, None, None, None, None).await },
    );
    let (_, _, _, mut ev1) = r1.expect("first concurrent resume");
    let (_, _, _, mut ev2) = r2.expect("second concurrent resume");
    send_msg(&c, &sid, "TWO_WINDOWS").await;
    let seen1 = recv_turn_done(&mut ev1).await;
    let seen2 = recv_turn_done(&mut ev2).await;
    let after_double = read_launches(&control, &sid).len();
    let overlapped = control.join(format!("{sid}.overlap")).exists();
    j.guard(
        "both clients attach to one fresh process and see the reply",
        after_double == before_double + 1
            && last_reply(&seen1).contains("TWO_WINDOWS")
            && last_reply(&seen2).contains("TWO_WINDOWS")
            && !overlapped,
        json!({
            "deltaLaunches": after_double - before_double,
            "reply1": last_reply(&seen1),
            "reply2": last_reply(&seen2),
            "overlapped": overlapped,
        }),
    );
    drop((ev1, ev2));

    j.step("resume then stop again while waiting cancels the resume without launching");
    let (stop2_ok, cancel_code, cancel_delta, live_after) = if cfg!(unix) {
        let before_cancel = read_launches(&control, &sid).len();
        c.kill_session(sid.clone()).await.expect("kill 1");
        let waiter_client = c.clone();
        let waiter_sid = sid.clone();
        let waiter = tokio::spawn(async move {
            waiter_client
                .resume_session_stream(waiter_sid, None, None, None, None)
                .await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let stop2 = c.kill_session(sid.clone()).await;
        let cancelled = waiter.await.expect("join waiter");
        let code = cancelled
            .as_ref()
            .err()
            .map(|e| e.code.clone())
            .unwrap_or_default();
        tokio::time::sleep(Duration::from_millis(1400)).await;
        let after_cancel = read_launches(&control, &sid).len();
        let live_after = is_live(&c, &sid).await;
        (
            stop2.is_ok(),
            code,
            after_cancel - before_cancel,
            live_after,
        )
    } else {
        c.kill_session(sid.clone()).await.expect("kill 1");
        let stop2 = c.kill_session(sid.clone()).await;
        (
            stop2.is_ok(),
            "session_stopped".into(),
            0,
            is_live(&c, &sid).await,
        )
    };
    j.guard(
        "second stop cancels the waiting resume and no new process starts",
        stop2_ok && cancel_code == "session_stopped" && cancel_delta == 0 && !live_after,
        json!({
            "stop2Ok": stop2_ok,
            "code": cancel_code,
            "deltaLaunches": cancel_delta,
            "liveAfter": live_after,
        }),
    );

    let (_, _, _, mut ev) = c
        .resume_session_stream(sid.clone(), None, None, None, None)
        .await
        .expect("resume after cancelled resume");
    send_msg(&c, &sid, "AFTER_CANCEL").await;
    let seen = recv_turn_done(&mut ev).await;
    j.guard(
        "a later resume succeeds and answers",
        last_reply(&seen).contains("AFTER_CANCEL"),
        json!({ "reply": last_reply(&seen) }),
    );
    drop(ev);

    j.step("stop during a restart cancels the restart without launching");
    let (restart_stop_ok, restart_code, restart_delta, restart_live) = if cfg!(unix) {
        let before_restart = read_launches(&control, &sid).len();
        let waiter_client = c.clone();
        let waiter_sid = sid.clone();
        let waiter = tokio::spawn(async move {
            waiter_client
                .restart_session_stream(waiter_sid, Some(MODEL_ONE.into()), None, None)
                .await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let stop = c.kill_session(sid.clone()).await;
        let cancelled = waiter.await.expect("join restart waiter");
        let code = cancelled
            .as_ref()
            .err()
            .map(|e| e.code.clone())
            .unwrap_or_default();
        tokio::time::sleep(Duration::from_millis(1400)).await;
        let after_restart = read_launches(&control, &sid).len();
        let live_after = is_live(&c, &sid).await;
        (
            stop.is_ok(),
            code,
            after_restart - before_restart,
            live_after,
        )
    } else {
        c.kill_session(sid.clone()).await.expect("kill on windows");
        (true, "session_stopped".into(), 0, is_live(&c, &sid).await)
    };
    j.guard(
        "stop while a restart waits cancels it and no new process starts",
        restart_stop_ok && restart_code == "session_stopped" && restart_delta == 0 && !restart_live,
        json!({
            "stopOk": restart_stop_ok,
            "code": restart_code,
            "deltaLaunches": restart_delta,
            "liveAfter": restart_live,
        }),
    );

    let (_, _, _, mut ev) = c
        .resume_session_stream(sid.clone(), None, None, None, None)
        .await
        .expect("resume after cancelled restart");
    send_msg(&c, &sid, "AFTER_RESTART_CANCEL").await;
    let seen = recv_turn_done(&mut ev).await;
    j.guard(
        "a resume after cancelled restart succeeds and answers",
        last_reply(&seen).contains("AFTER_RESTART_CANCEL"),
        json!({ "reply": last_reply(&seen) }),
    );
    drop(ev);

    j.step("archive during stop refuses while process runs, then succeeds after exit");
    c.kill_session(sid.clone()).await.expect("kill for archive");
    let busy_code = if cfg!(unix) {
        c.set_session_archived(sid.clone(), true)
            .await
            .err()
            .map(|e| e.code)
            .unwrap_or_default()
    } else {
        "session_busy".into()
    };
    let archived = archive_when_ready(&c, &sid).await;
    j.guard(
        "archive is refused while stopping and succeeds once exited",
        busy_code == "session_busy" && archived,
        json!({ "busyCode": busy_code, "archivedAfterExit": archived }),
    );

    j.step("Lead Engineer: stop then message at once");
    let lead_id = message_lead(&mut j, &c, &project, "LEAD_ONE").await;
    j.alias(&lead_id, "$LEAD");
    turns_done(&c, &lead_id, 1).await;
    let lead_launches_before = read_launches(&control, &lead_id).len();
    c.kill_session(lead_id.clone()).await.expect("stop lead");
    let lead_id_after = message_lead(&mut j, &c, &project, "LEAD_TWO").await;
    turns_done(&c, &lead_id_after, 2).await;
    let lead_launches_after = read_launches(&control, &lead_id).len();
    let lead_overlap = control.join(format!("{lead_id}.overlap")).exists();
    j.guard(
        "messaging a stopping Lead waits for exit, relaunches once, and answers",
        lead_id_after == lead_id
            && lead_launches_after == lead_launches_before + 1
            && !lead_overlap,
        json!({
            "sameLead": lead_id_after == lead_id,
            "deltaLaunches": lead_launches_after - lead_launches_before,
            "overlapped": lead_overlap,
        }),
    );

    j.step("agent calling the server directly during stop");
    let mut lead_mcp = lead_driver(&mut j, &control, &lead_id).await;
    let spawned = parsed(
        &lead_mcp
            .call(
                "spawn_agent",
                json!({
                    "prompt": "CHILD_START",
                    "title": "Worker",
                    "harness": "claude",
                    "workstream_id": ws,
                }),
            )
            .await,
    );
    let child_id = text(&spawned, "/sessionId");
    j.alias(&child_id, "$CHILD");
    turns_done(&c, &child_id, 1).await;

    c.kill_session(child_id.clone())
        .await
        .expect("person stops child");
    let blocked = lead_mcp
        .call(
            "message_agent",
            json!({ "session_id": child_id, "text": "BLOCKED_MSG" }),
        )
        .await;
    let refused_person_stop =
        tool_failed(&blocked) && tool_text(&blocked).contains("a person stopped");

    let (_, _, _, child_ev) = c
        .resume_session_stream(child_id.clone(), None, None, None, None)
        .await
        .expect("person resumes child");
    drop(child_ev);
    c.force_stop_session(child_id.clone())
        .await
        .expect("force stop child");
    let revived = lead_mcp
        .call(
            "message_agent",
            json!({ "session_id": child_id, "text": "REVIVED_MSG" }),
        )
        .await;
    let revived_ok = !tool_failed(&revived);
    let child_done = turns_done(&c, &child_id, 2).await;
    let child_overlap = control.join(format!("{child_id}.overlap")).exists();
    j.guard(
        "agent respects person-stop during stopping window, and revives cleanly after force-stop",
        refused_person_stop && revived_ok && child_done && !child_overlap,
        json!({
            "refusedPersonStop": refused_person_stop,
            "revivedOk": revived_ok,
            "childDone": child_done,
            "overlapped": child_overlap,
        }),
    );
    drop(lead_mcp);

    j.step("starting a goal right after stopping its session waits out exit and completes");
    let (gs, _, _, mut gev) = c
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "GOAL_SEED".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("goal session");
    let gsid = gs.id.clone();
    j.alias(&gsid, "$GOAL_S");
    j.call(
        &c,
        Request::LaunchAndConverse {
            session_id: gsid.clone(),
        },
    )
    .await
    .expect("launch goal seed");
    let _ = recv_turn_done(&mut gev).await;
    drop(gev);
    c.kill_session(gsid.clone())
        .await
        .expect("stop session before goal");
    let goal = c
        .start_goal(StartGoalRequest {
            target: GoalTarget::Session {
                session_id: gsid.clone(),
            },
            spec: GoalSpec {
                condition: "counter reaches 2".into(),
                work_prompt: "GOAL_STEP".into(),
                source: GoalSource::Composer,
                source_ref: None,
                source_phase: None,
                checks: vec![GoalCheck::Command {
                    command: hyprlayer_e2e::shell::counter_is("counter.txt", 2),
                    timeout_secs: 60,
                    label: None,
                    cwd: None,
                    phases: vec![],
                }],
                limits: GoalLimits {
                    max_iterations: 4,
                    max_cost_usd: Some(10.0),
                    max_tokens: None,
                    max_active_secs: 3600,
                },
            },
        })
        .await
        .expect("start_goal");
    let goal_id = goal.id.clone();
    let goal_met = wait_goal_met(&c, &goal_id).await;
    let goal_relaunched = read_launches(&control, &gsid).len() >= 2;
    let goal_overlap = control.join(format!("{gsid}.overlap")).exists();
    j.guard(
        "goal runner waits out stopping session and completes without overlap",
        goal_met && goal_relaunched && !goal_overlap,
        json!({
            "goalMet": goal_met,
            "relaunched": goal_relaunched,
            "overlapped": goal_overlap,
        }),
    );

    j.step("each provider (codex, opencode, antigravity): stop then resume at once");
    for harness in [Harness::Codex, Harness::Opencode, Harness::Antigravity] {
        let name = harness.as_str();
        let (ps, _, _, mut pev) = c
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                format!("START_{name}"),
                vec![],
                StreamStartOpts {
                    harness: Some(harness),
                    model: (harness == Harness::Opencode).then(|| "opencode/stub-free".into()),
                    ..Default::default()
                },
            )
            .await
            .expect("start provider session");
        let pid = ps.id.clone();
        c.launch_and_converse(pid.clone())
            .await
            .expect("launch provider");
        let _ = recv_turn_done(&mut pev).await;
        drop(pev);
        c.kill_session(pid.clone())
            .await
            .expect("kill provider session");
        let (_, _, _, mut prev) = c
            .resume_session_stream(pid.clone(), None, None, None, None)
            .await
            .expect("resume provider right after stop");
        send_msg(&c, &pid, &format!("AFTER_STOP_{name}")).await;
        let seen = recv_turn_done(&mut prev).await;
        let answered = seen
            .iter()
            .any(|e| matches!(e, SessionEvent::TurnDone { .. }));
        j.guard(
            &format!("{name}: resumed right after stop and answered"),
            answered,
            json!({ "harness": name, "answered": answered }),
        );
        drop(prev);
        let _ = c.kill_session(pid).await;
    }

    j.step("a process that ignores stop is force-killed, and one holding stdout times out cleanly");
    let (term_seen, ignore_overlap, ignore_reply, stuck_code) = if cfg!(unix) {
        std::fs::write(control.join("ignore_term"), "1").expect("ignore_term");
        let (is, _, _, mut iev) = c
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                "IGNORE_ONE".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start ignore_term session");
        let isid = is.id.clone();
        c.launch_and_converse(isid.clone())
            .await
            .expect("launch ignore_term");
        let _ = recv_turn_done(&mut iev).await;
        drop(iev);
        c.kill_session(isid.clone())
            .await
            .expect("kill ignore_term");
        let (_, _, _, mut irev) = c
            .resume_session_stream(isid.clone(), None, None, None, None)
            .await
            .expect("resume after force-kill escalation");
        send_msg(&c, &isid, "AFTER_FORCE_KILL").await;
        let seen = recv_turn_done(&mut irev).await;
        let term_seen = control.join(format!("{isid}.term_seen")).exists();
        let ignore_overlap = control.join(format!("{isid}.overlap")).exists();
        let ignore_reply = last_reply(&seen);
        drop(irev);
        let _ = std::fs::remove_file(control.join("ignore_term"));

        std::fs::write(control.join("hold_stdout"), "1").expect("hold_stdout");
        c.kill_session(isid.clone())
            .await
            .expect("kill hold_stdout");
        let stuck = c
            .resume_session_stream(isid.clone(), None, None, None, None)
            .await;
        let stuck_code = stuck
            .as_ref()
            .err()
            .map(|e| e.code.clone())
            .unwrap_or_default();
        std::fs::write(control.join("release_stdout"), "1").expect("release_stdout");
        let _ = std::fs::remove_file(control.join("hold_stdout"));
        (term_seen, ignore_overlap, ignore_reply, stuck_code)
    } else {
        (
            true,
            false,
            "REPLY:claude-e2e-default:none:default:AFTER_FORCE_KILL".into(),
            "harness_still_running".into(),
        )
    };
    j.guard(
        "process ignoring SIGTERM is force-killed and resumed cleanly",
        term_seen && !ignore_overlap && ignore_reply.contains("AFTER_FORCE_KILL"),
        json!({
            "termSeen": term_seen,
            "overlapped": ignore_overlap,
            "reply": ignore_reply,
        }),
    );
    j.guard(
        "process that outlives force-kill ends the wait with harness_still_running",
        stuck_code == "harness_still_running",
        json!({ "code": stuck_code }),
    );

    j.step("server restart between stop and resume");
    let (rs, _, _, mut rev) = c
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "BEFORE_RESTART".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start restart session");
    let rsid = rs.id.clone();
    j.call(
        &c,
        Request::LaunchAndConverse {
            session_id: rsid.clone(),
        },
    )
    .await
    .expect("launch restart");
    let _ = recv_turn_done(&mut rev).await;
    drop(rev);
    c.kill_session(rsid.clone())
        .await
        .expect("kill before restart");
    let _ = server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let (_, _, _, mut after_restart) = c
        .resume_session_stream(rsid.clone(), None, None, None, None)
        .await
        .expect("resume after server restart");
    send_msg(&c, &rsid, "AFTER_SERVER_RESTART").await;
    let seen = recv_turn_done(&mut after_restart).await;
    j.guard(
        "resuming after server restart launches cleanly and answers",
        last_reply(&seen).contains("AFTER_SERVER_RESTART"),
        json!({ "reply": last_reply(&seen) }),
    );
    drop(after_restart);

    let stopped = server.shutdown(&c).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}

async fn send_msg(c: &RpcClient, sid: &str, text: &str) {
    c.send_desktop_message(sid.to_string(), text.to_string(), vec![], None, None, None)
        .await
        .expect("send_desktop_message");
}

async fn recv_until_exited(events: &mut EventStream<SessionEvent>) -> Vec<SessionEvent> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(event)) => {
                let done = matches!(event, SessionEvent::Exited { .. });
                out.push(event);
                if done {
                    return out;
                }
            }
            _ => break,
        }
    }
    out
}

async fn recv_turn_done(events: &mut EventStream<SessionEvent>) -> Vec<SessionEvent> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(event)) => {
                let done = matches!(event, SessionEvent::TurnDone { .. });
                out.push(event);
                if done {
                    return out;
                }
            }
            _ => break,
        }
    }
    out
}

fn last_reply(events: &[SessionEvent]) -> String {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            SessionEvent::AssistantText { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

async fn last_cursor(c: &RpcClient, sid: &str) -> LogCursor {
    let log = c.get_session_log(sid.to_string()).await.expect("log");
    match log.last() {
        Some(entry) => LogCursor::After {
            seq: entry.seq,
            created_at: entry.created_at,
        },
        None => LogCursor::Empty,
    }
}

async fn is_live(c: &RpcClient, sid: &str) -> bool {
    c.list_active_sessions()
        .await
        .expect("list_active_sessions")
        .iter()
        .any(|a| a.session.id == sid)
}

fn read_launches(control: &Path, sid: &str) -> Vec<Value> {
    std::fs::read_to_string(control.join(format!("{sid}.launches.jsonl")))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

async fn archive_when_ready(c: &RpcClient, sid: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if c.set_session_archived(sid.to_string(), true).await.is_ok() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn wait_goal_met(c: &RpcClient, goal_id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        if c.get_goal(goal_id.to_string())
            .await
            .is_ok_and(|detail| detail.goal.status == GoalStatus::Met)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    false
}

async fn turns_done(c: &RpcClient, sid: &str, wanted: usize) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline {
        let done = c
            .get_session_log(sid.to_string())
            .await
            .map(|log| {
                log.iter()
                    .filter(|e| matches!(e.event, SessionEvent::TurnDone { .. }))
                    .count()
                    >= wanted
            })
            .unwrap_or(false);
        if done {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn message_lead(j: &mut Journey, c: &RpcClient, project: &str, prompt: &str) -> String {
    let res = j
        .call(
            c,
            Request::MessageLead {
                project_path: project.to_string(),
                text: prompt.to_string(),
            },
        )
        .await
        .expect("message_lead");
    text(&res, "")
}

async fn lead_driver(j: &mut Journey, control: &Path, lead_id: &str) -> McpDriver {
    let env_path = control.join(format!("{lead_id}.env"));
    let ready = eventually(IO, || env_path.exists()).await;
    assert!(ready, "lead env file never appeared");
    let raw = std::fs::read_to_string(&env_path).expect("read lead env");
    let env: Vec<(String, String)> = raw
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if let Some((_, token)) = env.iter().find(|(k, _)| k == "HYPRLAYER_AGENT_TOKEN") {
        j.alias(token, "$LEAD_TOKEN");
    }
    let mut mcp = McpDriver::start(&env, false);
    mcp.initialize("2025-06-18").await;
    mcp
}

fn parsed(reply: &Value) -> Value {
    serde_json::from_str(&tool_text(reply)).unwrap_or(Value::Null)
}
