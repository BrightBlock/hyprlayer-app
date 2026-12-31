use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hyprlayer_core::models::merge_line::MergePlace;
use hyprlayer_core::models::session::QuestionAnswers;
use hyprlayer_core::models::{
    NoticeAbout, WatchDown, WatchHeadline, WatchLine, WatchNeed, WatchNeedKind, WatchQueueState,
    WatchSnapshot,
};
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::{Harness, SessionEvent, Stage, WorktreeMode};
use hyprlayer_e2e::fake_gh::{self, FakePr, open_pr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, server_binary, text};
use hyprlayer_proto::{Outcome, PROTOCOL_VERSION, WireError};
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_server::transport::{Control, FrameReader, FrameWriter};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

const IO: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(1400);

const CLAUDE_STUB: &str = r#"#!/bin/sh
[ "$1" = --version ] && { echo '2.1.322 (Claude Code)'; exit 0; }
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
[ -n "$HYPRLAYER_AGENT_TOKEN" ] && printf '%s' "$HYPRLAYER_AGENT_TOKEN" > "$(dirname "$0")/../agent-token"
turn=0
while IFS= read -r line; do
  case "$line" in
    *control_response*|*'"subtype":"initialize"'*) continue ;;
  esac
  turn=$((turn + 1))
  [ "$turn" = 1 ] && printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
  case "$line" in
    *ASK_BOTH*)
      printf '{"type":"control_request","request_id":"req-same","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo SECRET_PERM_CMD"}}}\n'
      printf '{"type":"control_request","request_id":"q-%s","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"SECRET_QUESTION_BODY?","header":"Ship","multiSelect":false,"options":[{"label":"Yes","description":"ship now"},{"label":"No","description":"hold"}]}]}}}\n' "$turn"
      IFS= read -r _ || break
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-%s","name":"Read","input":{"file_path":"README.md"}}]},"session_id":"%s"}\n' "$turn" "$sid"
      IFS= read -r _ || break
      ;;
    *ASK_QUESTION*)
      printf '{"type":"control_request","request_id":"q-%s","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"SECRET_QUESTION_BODY?","header":"Ship","multiSelect":false,"options":[{"label":"Yes","description":"ship now"},{"label":"No","description":"hold"}]}]}}}\n' "$turn"
      IFS= read -r _ || break
      ;;
    *ASK_PERMISSION*)
      printf '{"type":"control_request","request_id":"req-same","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"echo SECRET_PERM_CMD"}}}\n'
      IFS= read -r _ || break
      ;;
  esac
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"SECRET_REPLY_TEXT_%s"}]},"session_id":"%s"}\n' "$turn" "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"SECRET_REPLY_TEXT_%s","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":11,"output_tokens":4,"cache_read_input_tokens":0,"cache_creation_input_tokens":7},"modelUsage":{"claude-e2e":{"contextWindow":200000}}}\n' "$turn" "$sid" "$turn"
done
"#;

const FAILING_CHECK: &str = if cfg!(windows) {
    "if (Test-Path bad.txt) { Write-Output 'SECRET_MERGE_FAIL_OUTPUT_MARKER'; exit 1 }"
} else {
    "if [ -f bad.txt ]; then echo SECRET_MERGE_FAIL_OUTPUT_MARKER; exit 1; fi"
};

struct Watcher {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::UnboundedReceiver<(String, WatchLine)>,
    raw_seen: Vec<String>,
}

impl Watcher {
    fn spawn(sandbox: &Sandbox) -> Self {
        let mut child = Command::new(server_binary())
            .args(["watch", "--json"])
            .env_clear()
            .envs(sandbox.server_env())
            .current_dir(&sandbox.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn hyprlayer-server watch --json");
        child
            .id()
            .into_iter()
            .for_each(|pid| sandbox.ends_with_test(pid));
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("watch stdout");
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let parsed: WatchLine = serde_json::from_str(&line)
                    .unwrap_or_else(|e| panic!("bad watch json {line}: {e}"));
                if tx.send((line, parsed)).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines: rx,
            raw_seen: Vec::new(),
        }
    }

    async fn next(&mut self, within: Duration) -> Option<WatchLine> {
        let (raw, parsed) = tokio::time::timeout(within, self.lines.recv())
            .await
            .ok()??;
        self.raw_seen.push(raw);
        Some(parsed)
    }

    async fn next_matching(
        &mut self,
        within: Duration,
        mut pred: impl FnMut(&WatchLine) -> bool,
    ) -> Option<WatchLine> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return None;
            }
            let line = self.next(rem).await?;
            if pred(&line) {
                return Some(line);
            }
        }
    }

    async fn next_snapshot(
        &mut self,
        within: Duration,
        mut pred: impl FnMut(&WatchSnapshot) -> bool,
    ) -> Option<WatchSnapshot> {
        self.next_matching(within, |line| match line {
            WatchLine::Snapshot(snap) => pred(snap),
            _ => false,
        })
        .await
        .and_then(|line| match line {
            WatchLine::Snapshot(snap) => Some(snap),
            _ => None,
        })
    }

    async fn count_quiet(&mut self, within: Duration) -> usize {
        let deadline = tokio::time::Instant::now() + within;
        let mut count = 0;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return count;
            }
            match tokio::time::timeout(rem, self.lines.recv()).await {
                Ok(Some((raw, _))) => {
                    self.raw_seen.push(raw);
                    count += 1;
                }
                _ => return count,
            }
        }
    }

    async fn send_stdin(&mut self, text: &str) {
        if let Some(stdin) = self.stdin.as_mut() {
            stdin.write_all(text.as_bytes()).await.expect("write stdin");
            stdin.flush().await.expect("flush stdin");
        }
    }

    async fn close_and_exit(mut self, within: Duration) -> Option<i32> {
        drop(self.stdin.take());
        tokio::time::timeout(within, self.child.wait())
            .await
            .ok()?
            .ok()?
            .code()
    }
}

fn find_need<'a>(snap: &'a WatchSnapshot, kind: WatchNeedKind) -> Option<&'a WatchNeed> {
    snap.projects
        .iter()
        .flat_map(|p| p.needs.iter())
        .find(|n| n.kind == kind)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watch() {
    let mut sandbox = Sandbox::new();
    sandbox.stage_tool("claude", CLAUDE_STUB);
    let gh_state = fake_gh::stage(&mut sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let _bare = fake_gh::github(&mut sandbox, &gh_state, &repo);
    let mut j = Journey::new("watch", &sandbox);

    j.step("refuse watch --json when HYPRLAYER_AGENT_TOKEN is set");
    let refused_cli = Command::new(server_binary())
        .args(["watch", "--json"])
        .env_clear()
        .envs(sandbox.server_env())
        .env("HYPRLAYER_AGENT_TOKEN", "fake-agent-token")
        .stdin(Stdio::piped())
        .output()
        .await
        .expect("run watch under agent token");
    j.guard(
        "agent token exits 2 with no stdout",
        refused_cli.status.code() == Some(2) && refused_cli.stdout.is_empty(),
        json!({
            "code": refused_cli.status.code(),
            "stdoutEmpty": refused_cli.stdout.is_empty(),
        }),
    );

    j.step("watch with no server prints NotRunning once and starts nothing");
    let mut watcher1 = Watcher::spawn(&sandbox);
    let first = watcher1.next(IO).await;
    let extra = watcher1.count_quiet(QUIET).await;
    let started_server = sandbox.socket().exists();
    j.guard(
        "one NotRunning line and no server started",
        matches!(first, Some(WatchLine::Down { reason: WatchDown::NotRunning }))
            && extra == 0
            && !started_server,
        json!({
            "firstIsNotRunning": matches!(first, Some(WatchLine::Down { reason: WatchDown::NotRunning })),
            "extraLines": extra,
            "serverStarted": started_server,
        }),
    );

    j.step("an older server without watch emits TooOld once with no retry storm");
    let old_sandbox = Sandbox::new();
    let mut listener =
        hyprlayer_server::socket::Listener::bind(&old_sandbox.app_data).expect("bind mock server");
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count_task = req_count.clone();
    let mock_task = tokio::spawn(async move {
        let stream = listener.accept().await.expect("accept mock watch");
        let (rd, wr) = tokio::io::split(stream);
        let mut reader = FrameReader::new(rd);
        let mut writer = FrameWriter::new(wr);
        writer
            .write_control(&Control::Hello {
                protocol_version: PROTOCOL_VERSION,
                build: None,
                version: Some("0.10.5".to_string()),
                features: Vec::new(),
                stream_window: None,
                os: None,
            })
            .await
            .expect("write mock hello");
        let _ = reader.next_control().await.expect("read client hello");
        while let Ok(Ok(Some(control))) =
            tokio::time::timeout(Duration::from_millis(1600), reader.next_control()).await
        {
            if let Control::StreamRequest { id, .. } = control {
                req_count_task.fetch_add(1, Ordering::SeqCst);
                let _ = writer
                    .write_control(&Control::StreamResponse {
                        id,
                        outcome: Outcome::Err(WireError::unsupported_command()),
                    })
                    .await;
            }
        }
    });
    let mut old_watcher = Watcher::spawn(&old_sandbox);
    let too_old = old_watcher.next(IO).await;
    let extra_old = old_watcher.count_quiet(Duration::from_millis(1200)).await;
    let old_exit = old_watcher.close_and_exit(IO).await;
    let _ = mock_task.await;
    let mock_reqs = req_count.load(Ordering::SeqCst);
    j.guard(
        "one TooOld line and one request",
        matches!(
            too_old,
            Some(WatchLine::Down {
                reason: WatchDown::TooOld
            })
        ) && extra_old == 0
            && mock_reqs == 1
            && old_exit == Some(0),
        json!({
            "tooOld": matches!(too_old, Some(WatchLine::Down { reason: WatchDown::TooOld })),
            "extraLines": extra_old,
            "requests": mock_reqs,
            "exit": old_exit,
        }),
    );

    j.step("server starts and watcher reconnects with an unattended snapshot");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let initial = watcher1.next_snapshot(IO, |_| true).await;
    let started_at_1 = initial.as_ref().map(|s| s.started_at).unwrap_or(0.0);
    let quiet_lines = watcher1.count_quiet(QUIET).await;
    j.guard(
        "same watcher gets snapshot with attended false and stays quiet when idle",
        initial.as_ref().is_some_and(|s| {
            s.format == 1
                && s.server_version == hyprlayer_server::VERSION
                && !s.attended
                && s.started_at > 0.0
                && s.total_projects == 0
                && s.projects.is_empty()
        }) && quiet_lines == 0,
        json!({
            "gotInitial": initial.is_some(),
            "attended": initial.as_ref().map(|s| s.attended),
            "totalProjects": initial.as_ref().map(|s| s.total_projects),
            "quietLines": quiet_lines,
        }),
    );

    j.step("announced client flips attended true and back to false on disconnect");
    let raw_app = hyprlayer_server::socket::connect(server.socket())
        .await
        .expect("connect raw app");
    let (rd, wr) = tokio::io::split(raw_app);
    let mut app_reader = FrameReader::new(rd);
    let mut app_writer = FrameWriter::new(wr);
    let _ = app_reader.next_control().await.expect("app server hello");
    app_writer
        .write_control(&Control::Hello {
            protocol_version: PROTOCOL_VERSION,
            build: None,
            version: None,
            features: Vec::new(),
            stream_window: None,
            os: None,
        })
        .await
        .expect("app client hello");
    app_writer
        .write_control(&Control::Request {
            id: 1,
            body: Request::AnnounceClient {
                client_id: "e2e-app".into(),
                device: "e2e-device".into(),
                capabilities: TARGETED_EVENTS.iter().map(|s| s.to_string()).collect(),
            },
        })
        .await
        .expect("write announce_client");
    let _ = app_reader.next_control().await.expect("announce reply");
    let attended_on = watcher1.next_snapshot(IO, |s| s.attended).await;
    drop(app_reader);
    drop(app_writer);
    let attended_off = watcher1.next_snapshot(IO, |s| !s.attended).await;
    j.guard(
        "attended tracks announced desktop connections",
        attended_on.is_some() && attended_off.is_some(),
        json!({
            "on": attended_on.is_some(),
            "off": attended_off.is_some(),
        }),
    );

    j.step("agent asks twice, is answered, and leaks no prompt or queue summary text");
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "Watch work").await;
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS_WATCH");

    client
        .add_lead_queue_item(
            project.clone(),
            "Queued task".into(),
            "SECRET_QUEUE_SUMMARY_MARKER".into(),
        )
        .await
        .expect("add_lead_queue_item");

    let (session, _, _, mut events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "ASK_PERMISSION SECRET_PROMPT_MARKER".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session_stream");
    let sid = session.id.clone();
    client
        .launch_and_converse(sid.clone())
        .await
        .expect("launch_and_converse");

    let snap_perm = watcher1
        .next_snapshot(IO, |s| find_need(s, WatchNeedKind::Permission).is_some())
        .await;
    let perm_need = snap_perm
        .as_ref()
        .and_then(|s| find_need(s, WatchNeedKind::Permission))
        .cloned();
    let perm_id = perm_need.as_ref().map(|n| n.id.clone()).unwrap_or_default();
    let queue_ok = snap_perm.as_ref().is_some_and(|s| {
        s.projects.iter().any(|p| {
            p.queue.planned == 1
                && p.queue
                    .front
                    .as_ref()
                    .is_some_and(|f| f.title == "Queued task" && f.state == WatchQueueState::Queued)
        })
    });
    let ask_not_run = snap_perm.as_ref().is_some_and(|s| {
        s.projects
            .iter()
            .all(|p| p.running.iter().all(|r| r.id != format!("session:{sid}")))
    });
    let headline_ok = snap_perm.as_ref().is_some_and(|s| {
        s.total_projects == 1
            && s.projects.first().is_some_and(|p| {
                matches!(
                    p.headline,
                    Some(WatchHeadline::Need {
                        need_kind: WatchNeedKind::Permission,
                        ..
                    })
                )
            })
    });
    j.guard(
        "permission ask appears as a need and not also a run",
        perm_need.as_ref().is_some_and(|n| {
            n.workstream_id.as_deref() == Some(ws.as_str())
                && n.target
                    == NoticeAbout::Session {
                        session_id: sid.clone(),
                    }
        }) && queue_ok
            && ask_not_run
            && headline_ok,
        json!({
            "hasPermNeed": perm_need.is_some(),
            "queueOk": queue_ok,
            "askNotRun": ask_not_run,
            "headlineOk": headline_ok,
        }),
    );

    client
        .respond_permission(sid.clone(), "req-same".into(), true, None)
        .await
        .expect("respond_permission");
    while let Some(ev) = tokio::time::timeout(IO, events.recv())
        .await
        .expect("turn 1 event")
    {
        if matches!(ev, SessionEvent::TurnDone { .. }) {
            break;
        }
    }
    let cleared_1 = watcher1
        .next_snapshot(IO, |s| {
            s.projects
                .iter()
                .all(|p| p.needs.is_empty() && p.running.is_empty())
        })
        .await;
    j.guard(
        "answered permission clears at the next snapshot",
        cleared_1.is_some(),
        json!({ "cleared": cleared_1.is_some() }),
    );

    client
        .send_user_message(
            sid.clone(),
            "ASK_BOTH SECRET_QUESTION_MARKER".into(),
            vec![],
            None,
            None,
            None,
        )
        .await
        .expect("send_user_message");
    let snap_q = watcher1
        .next_snapshot(IO, |s| find_need(s, WatchNeedKind::Question).is_some())
        .await;
    let q_id = snap_q
        .as_ref()
        .and_then(|s| find_need(s, WatchNeedKind::Question))
        .map(|n| n.id.clone())
        .unwrap_or_default();

    let mut answers = BTreeMap::new();
    answers.insert("SECRET_QUESTION_BODY?".to_string(), "Yes".to_string());
    client
        .answer_question(sid.clone(), "q-2".into(), QuestionAnswers(answers))
        .await
        .expect("answer_question");
    let snap_perm_2 = watcher1
        .next_snapshot(IO, |s| find_need(s, WatchNeedKind::Permission).is_some())
        .await;
    let perm_id_2 = snap_perm_2
        .as_ref()
        .and_then(|s| find_need(s, WatchNeedKind::Permission))
        .map(|n| n.id.clone())
        .unwrap_or_default();
    let state_still_question = client
        .list_active_sessions()
        .await
        .expect("list_active_sessions")
        .into_iter()
        .find(|a| a.session.id == sid)
        .is_some_and(|a| a.session.state == hyprlayer_core::SessionState::AwaitingQuestion);
    j.guard(
        "remaining ask keeps its own kind despite stale state and reused request id gets a new need id",
        !perm_id.is_empty()
            && !q_id.is_empty()
            && !perm_id_2.is_empty()
            && perm_id != q_id
            && perm_id != perm_id_2
            && state_still_question,
        json!({
            "distinctFromQuestion": !perm_id.is_empty() && !q_id.is_empty() && perm_id != q_id,
            "distinctReusedRequestId": !perm_id.is_empty() && !perm_id_2.is_empty() && perm_id != perm_id_2,
            "remainingIsPermission": snap_perm_2.is_some(),
            "stateStillQuestion": state_still_question,
        }),
    );

    client
        .respond_permission(sid.clone(), "req-same".into(), true, None)
        .await
        .expect("respond_permission 2");
    while let Some(ev) = tokio::time::timeout(IO, events.recv())
        .await
        .expect("turn 2 event")
    {
        if matches!(ev, SessionEvent::TurnDone { .. }) {
            break;
        }
    }
    let cleared_2 = watcher1
        .next_snapshot(IO, |s| {
            s.projects
                .iter()
                .all(|p| p.needs.is_empty() && p.running.is_empty())
        })
        .await;
    j.guard(
        "answered remaining permission clears too",
        cleared_2.is_some(),
        json!({ "cleared": cleared_2.is_some() }),
    );
    drop(events);

    j.step("an agent connection is refused the watch stream and set_watch_open");
    let token_path = sandbox.root.join("agent-token");
    let agent_token = std::fs::read_to_string(&token_path).expect("read minted agent token");
    let agent_conn = server.connect().await;
    agent_conn
        .announce_agent(agent_token)
        .await
        .expect("announce_agent");
    let stream_denied = agent_conn.watch_stream(false).await.err().map(|e| e.code);
    let open_denied = agent_conn
        .set_watch_open(1, true)
        .await
        .err()
        .map(|e| e.code);
    drop(agent_conn);
    j.guard(
        "agent connection cannot open watch stream or toggle panel state",
        stream_denied.as_deref() == Some("agent_control_denied")
            && open_denied.as_deref() == Some("agent_control_denied"),
        json!({ "stream": stream_denied, "open": open_denied }),
    );

    j.step("two readers stay independent, open emits stats, and a burst coalesces");
    let mut watcher2 = Watcher::spawn(&sandbox);
    let snap2 = watcher2.next_snapshot(IO, |_| true).await;
    watcher1.send_stdin("open\n").await;
    let stats = watcher1
        .next_matching(IO, |line| matches!(line, WatchLine::Stats(_)))
        .await;
    let w2_stats = watcher2.count_quiet(Duration::from_millis(400)).await;
    watcher1.send_stdin("closed\n").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = watcher1.count_quiet(Duration::from_millis(150)).await;

    let mut burst_ids = Vec::new();
    for i in 0..10 {
        let item = client
            .add_lead_queue_item(project.clone(), format!("Burst {i}"), "SECRET_BURST".into())
            .await
            .expect("burst add");
        burst_ids.push(item.id);
    }
    let mut burst_snaps = 0usize;
    let mut saw_all_11 = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Some(WatchLine::Snapshot(snap)) =
            watcher1.next(rem.min(Duration::from_millis(1500))).await
        {
            burst_snaps += 1;
            if snap.projects.iter().any(|p| p.queue.planned == 11) {
                saw_all_11 = true;
                break;
            }
        }
    }
    let w2_exit = watcher2.close_and_exit(IO).await;
    client
        .remove_lead_queue_item(project.clone(), burst_ids[0].clone())
        .await
        .expect("remove queue item");
    let w1_after_w2 = watcher1
        .next_snapshot(IO, |s| s.projects.iter().any(|p| p.queue.planned == 10))
        .await;
    j.guard(
        "stats follow open, burst coalesces, and ending reader 2 leaves reader 1 running",
        snap2.is_some()
            && matches!(stats, Some(WatchLine::Stats(ref st)) if st.cpus > 0 && st.memory_total > 0.0)
            && w2_stats == 0
            && saw_all_11
            && burst_snaps <= 4
            && w2_exit == Some(0)
            && w1_after_w2.is_some(),
        json!({
            "watcher2Initial": snap2.is_some(),
            "statsOk": matches!(stats, Some(WatchLine::Stats(_))),
            "watcher2NoStats": w2_stats == 0,
            "sawAll11": saw_all_11,
            "burstCoalesced": burst_snaps <= 4,
            "watcher2Exit": w2_exit,
            "watcher1StillWorks": w1_after_w2.is_some(),
        }),
    );

    j.step("merge failure persists across shutdown_when_idle and restart with the same need id");
    client
        .set_scripts(
            project.clone(),
            ScriptSettings {
                check: Some(FAILING_CHECK.to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("set_scripts");
    sandbox.git(&repo, &["checkout", "--quiet", "-b", "bad-merge"]);
    std::fs::write(repo.join("bad.txt"), "fail\n").expect("write bad.txt");
    sandbox.git(&repo, &["add", "bad.txt"]);
    sandbox.git(&repo, &["commit", "--quiet", "--message", "bad merge"]);
    sandbox.git(
        &repo,
        &["push", "--quiet", "origin", "HEAD:refs/heads/bad-merge"],
    );
    sandbox.git(&repo, &["checkout", "--quiet", "main"]);
    open_pr(
        &gh_state,
        "bad-merge",
        FakePr {
            merge_state: "CLEAN",
            ..FakePr::new(42, "OPEN")
        },
    );
    let bad_ws_view = j
        .call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Bad PR".into(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some("bad-merge".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create bad-merge workstream");
    let bad_ws = text(&bad_ws_view, "/item/id");
    j.alias(&bad_ws, "$WS_BAD_MERGE");
    client
        .join_merge_line(bad_ws.clone(), MergePlace::Back, None)
        .await
        .expect("join_merge_line");

    let snap_fail_1 = watcher1
        .next_snapshot(Duration::from_secs(40), |s| {
            find_need(s, WatchNeedKind::MergeFailed).is_some()
        })
        .await;
    let merge_id_1 = snap_fail_1
        .as_ref()
        .and_then(|s| find_need(s, WatchNeedKind::MergeFailed))
        .map(|n| n.id.clone())
        .unwrap_or_default();

    let mut server = server;
    let idle_stop = client
        .shutdown_when_idle()
        .await
        .expect("shutdown_when_idle");
    let server_exited = server.exited(IO).await.is_some_and(|s| s.success());
    let down_after_stop = watcher1
        .next_matching(IO, |line| {
            matches!(
                line,
                WatchLine::Down {
                    reason: WatchDown::NotRunning
                }
            )
        })
        .await;

    let server2 = Server::start(&sandbox).await;
    let client2 = server2.client();
    let snap_fail_2 = watcher1
        .next_snapshot(IO, |s| {
            s.started_at != started_at_1 && find_need(s, WatchNeedKind::MergeFailed).is_some()
        })
        .await;
    let merge_id_2 = snap_fail_2
        .as_ref()
        .and_then(|s| find_need(s, WatchNeedKind::MergeFailed))
        .map(|n| n.id.clone())
        .unwrap_or_default();
    client2
        .take_out_merge_entry(bad_ws.clone())
        .await
        .expect("take_out_merge_entry");
    let cleared_merge = watcher1
        .next_snapshot(IO, |s| find_need(s, WatchNeedKind::MergeFailed).is_none())
        .await;
    j.guard(
        "shutdown_when_idle succeeds with watcher attached and merge need keeps its id across restart",
        idle_stop
            && server_exited
            && down_after_stop.is_some()
            && !merge_id_1.is_empty()
            && merge_id_1 == merge_id_2
            && cleared_merge.is_some(),
        json!({
            "idleStop": idle_stop,
            "serverExited": server_exited,
            "sawNotRunning": down_after_stop.is_some(),
            "sameMergeNeedId": !merge_id_1.is_empty() && merge_id_1 == merge_id_2,
            "clearedMerge": cleared_merge.is_some(),
        }),
    );

    j.step("shared ordering, headline, total_projects, and stopped merge queue");
    let repo_beta = sandbox.fixture_repo("beta", &[("README.md", "# beta\n")]);
    let beta_project = onboard_and_import(&mut j, &client2, &sandbox, &repo_beta).await;
    let demo_ws2_view = create_workstream(&mut j, &client2, &project, "Watch second ask").await;
    let demo_ws2 = text(&demo_ws2_view, "/item/id");
    j.alias(&demo_ws2, "$WS_WATCH_DEMO2");
    let beta_ws_view = create_workstream(&mut j, &client2, &beta_project, "Beta ask").await;
    let beta_ws = text(&beta_ws_view, "/item/id");
    j.alias(&beta_ws, "$WS_WATCH_BETA");

    let (s_demo_old, _, _, mut ev_demo_old) = client2
        .start_stage_session_stream(
            ws.clone(),
            Stage::Implement,
            "ASK_PERMISSION older demo ask".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start older demo ask");
    client2
        .launch_and_converse(s_demo_old.id.clone())
        .await
        .expect("launch older demo ask");
    let _ = watcher1
        .next_snapshot(IO, |s| {
            s.projects
                .iter()
                .any(|p| p.path == project && !p.needs.is_empty())
        })
        .await;
    tokio::time::sleep(Duration::from_millis(60)).await;

    let (s_demo_new, _, _, mut ev_demo_new) = client2
        .start_stage_session_stream(
            demo_ws2.clone(),
            Stage::Plan,
            "ASK_QUESTION newer demo ask".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start newer demo ask");
    client2
        .launch_and_converse(s_demo_new.id.clone())
        .await
        .expect("launch newer demo ask");
    let (s_beta, _, _, mut ev_beta) = client2
        .start_stage_session_stream(
            beta_ws.clone(),
            Stage::Validate,
            "ASK_PERMISSION newer beta ask".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start beta ask");
    client2
        .launch_and_converse(s_beta.id.clone())
        .await
        .expect("launch beta ask");

    let snap_order = watcher1
        .next_snapshot(IO, |s| {
            s.total_projects == 2
                && s.projects
                    .iter()
                    .find(|p| p.path == project)
                    .is_some_and(|p| p.needs.len() == 2)
                && s.projects
                    .iter()
                    .find(|p| p.path == beta_project)
                    .is_some_and(|p| p.needs.len() == 1)
        })
        .await;
    let demo_first = snap_order
        .as_ref()
        .and_then(|s| s.projects.first())
        .is_some_and(|p| p.path == project);
    let demo_needs_oldest_first = snap_order
        .as_ref()
        .and_then(|s| s.projects.iter().find(|p| p.path == project))
        .is_some_and(|p| {
            p.needs.len() == 2
                && p.needs[0].kind == WatchNeedKind::Permission
                && p.needs[1].kind == WatchNeedKind::Question
                && matches!(
                    p.headline,
                    Some(WatchHeadline::Need {
                        need_kind: WatchNeedKind::Permission,
                        ..
                    })
                )
        });

    client2
        .respond_permission(s_demo_old.id.clone(), "req-same".into(), true, None)
        .await
        .expect("allow demo old");
    let mut demo_q_answers = BTreeMap::new();
    demo_q_answers.insert("SECRET_QUESTION_BODY?".to_string(), "Yes".to_string());
    client2
        .answer_question(
            s_demo_new.id.clone(),
            "q-1".into(),
            QuestionAnswers(demo_q_answers),
        )
        .await
        .expect("answer demo new");
    for ev_rx in [&mut ev_demo_old, &mut ev_demo_new] {
        while let Some(ev) = tokio::time::timeout(IO, ev_rx.recv())
            .await
            .expect("demo turn done")
        {
            if matches!(ev, SessionEvent::TurnDone { .. }) {
                break;
            }
        }
    }
    let snap_beta_first = watcher1
        .next_snapshot(IO, |s| {
            s.projects
                .first()
                .is_some_and(|p| p.path == beta_project && !p.needs.is_empty())
                && s.projects
                    .get(1)
                    .is_some_and(|p| p.path == project && p.needs.is_empty())
        })
        .await;

    client2
        .respond_permission(s_beta.id.clone(), "req-same".into(), true, None)
        .await
        .expect("allow beta");
    while let Some(ev) = tokio::time::timeout(IO, ev_beta.recv())
        .await
        .expect("beta turn done")
    {
        if matches!(ev, SessionEvent::TurnDone { .. }) {
            break;
        }
    }
    drop((ev_demo_old, ev_demo_new, ev_beta));

    std::fs::write(repo.join("bad.txt"), "fail main\n").expect("write main bad.txt");
    sandbox.git(&repo, &["add", "bad.txt"]);
    sandbox.git(&repo, &["commit", "--quiet", "--message", "break main"]);
    sandbox.git(&repo, &["push", "--quiet", "origin", "main"]);
    sandbox.git(&repo, &["checkout", "--quiet", "-b", "good-pr"]);
    std::fs::write(repo.join("ok.txt"), "ok\n").expect("write ok.txt");
    sandbox.git(&repo, &["add", "ok.txt"]);
    sandbox.git(&repo, &["commit", "--quiet", "--message", "good pr"]);
    sandbox.git(
        &repo,
        &["push", "--quiet", "origin", "HEAD:refs/heads/good-pr"],
    );
    sandbox.git(&repo, &["checkout", "--quiet", "main"]);
    open_pr(
        &gh_state,
        "good-pr",
        FakePr {
            merge_state: "CLEAN",
            ..FakePr::new(43, "OPEN")
        },
    );
    let stopped_ws_view = j
        .call(
            &client2,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Good PR on broken main".into(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some("good-pr".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create good-pr workstream");
    let stopped_ws = text(&stopped_ws_view, "/item/id");
    j.alias(&stopped_ws, "$WS_STOPPED_QUEUE");
    client2
        .join_merge_line(stopped_ws.clone(), MergePlace::Back, None)
        .await
        .expect("join stopped merge line");

    let snap_stopped = watcher1
        .next_snapshot(Duration::from_secs(40), |s| {
            s.projects
                .iter()
                .find(|p| p.path == project)
                .is_some_and(|p| p.queue.stopped)
        })
        .await;
    let queue_stopped_ok = snap_stopped
        .as_ref()
        .and_then(|s| s.projects.iter().find(|p| p.path == project))
        .is_some_and(|p| {
            p.queue.stopped
                && p.queue.front.as_ref().is_some_and(|f| {
                    f.state == WatchQueueState::Stopped && f.title == "main fails its check"
                })
                && p.needs
                    .iter()
                    .any(|n| n.kind == WatchNeedKind::MergeStopped)
        });
    client2
        .take_out_merge_entry(stopped_ws.clone())
        .await
        .expect("take out stopped merge entry");

    j.guard(
        "project order, need order, headline, total_projects, and stopped queue come from Rust",
        demo_first && demo_needs_oldest_first && snap_beta_first.is_some() && queue_stopped_ok,
        json!({
            "demoFirst": demo_first,
            "demoNeedsOldestFirst": demo_needs_oldest_first,
            "betaFirstAfterClear": snap_beta_first.is_some(),
            "queueStoppedOk": queue_stopped_ok,
        }),
    );

    j.step("no secret or message text leaked and unknown future fields decode cleanly");
    let leaked: Vec<&str> = [
        "SECRET_PROMPT_MARKER",
        "SECRET_QUESTION_MARKER",
        "SECRET_QUESTION_BODY",
        "SECRET_PERM_CMD",
        "SECRET_QUEUE_SUMMARY_MARKER",
        "SECRET_REPLY_TEXT_",
        "SECRET_BURST",
        "SECRET_MERGE_FAIL_OUTPUT_MARKER",
    ]
    .into_iter()
    .filter(|marker| watcher1.raw_seen.iter().any(|line| line.contains(marker)))
    .collect();
    let unknown_samples = [
        r#"{"kind":"futureKind","extra":123}"#,
        r#"{"kind":"down","reason":"futureReason","extra":true}"#,
        r#"{"kind":"snapshot","format":1,"serverVersion":"9.0.0","serverNow":1,"startedAt":1,"attended":false,"notify":true,"totalProjects":1,"extraField":42,"projects":[{"path":"/p","name":"p","headline":{"kind":"futureHeadline","extra":1},"needs":[{"id":"x","kind":"futureNeed","title":"t","target":{"kind":"futureTarget","foo":"bar"}}],"running":[{"id":"r","title":"t","stage":"futureStage","lead":false,"target":{"kind":"session","sessionId":"s"}}],"queue":{"planned":0,"merging":0,"stopped":false,"front":{"title":"q","state":"futureState"}}}]}"#,
    ];
    let forward_ok = unknown_samples
        .iter()
        .all(|raw| serde_json::from_str::<WatchLine>(raw).is_ok());
    let w1_exit = watcher1.close_and_exit(IO).await;
    j.guard(
        "zero leaks, forward-compatible decoding, and clean exit on stdin EOF",
        leaked.is_empty() && forward_ok && w1_exit == Some(0),
        json!({
            "leaked": leaked,
            "forwardOk": forward_ok,
            "exit": w1_exit,
        }),
    );

    let stopped = server2.shutdown(&client2).await;
    assert!(stopped.status.success(), "second server stops cleanly");
    j.finish();
}
