use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hyprlayer_client::paths::AppPaths;
use hyprlayer_client::ssh::SshSetup;
use hyprlayer_client::watch::stream_all_with_ssh;
use hyprlayer_core::models::merge_line::MergePlace;
use hyprlayer_core::models::session::{
    CutBy, ExitOutcome, QuestionAnswers, Session, SessionOrigin, SessionState,
};
use hyprlayer_core::models::workstream::{ObservedPr, PrState};
use hyprlayer_core::models::{
    LeadQueueState, NoticeAbout, PtyAgent, PtyAgentState, PtyAgentStatus, WatchDown, WatchHeadline,
    WatchLine, WatchNeed, WatchNeedKind, WatchProject, WatchQueue, WatchQueueState,
    WatchServerState, WatchSnapshot, WatchTargetKind,
};
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::watch::{
    FAILED_WINDOW_MS, WatchInput, WatchProjectInput, WatchPtyInput, WatchQueueItem,
    WatchRecentWorkstream, WatchSessionInput, WatchSourceInput, WatchWorkstreamMeta,
    build_snapshot, merge_snapshots,
};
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
    *WAIT_INTERRUPT_CRASH*)
      while IFS= read -r ctrl; do
        case "$ctrl" in
          *'"subtype":"interrupt"'*)
            printf '{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","result":"Interrupted.","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":5,"output_tokens":2,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"modelUsage":{"claude-e2e":{"contextWindow":200000}}}\n' "$sid" "$turn"
            exit 1
            ;;
        esac
      done
      exit 1
      ;;
    *WAIT_INTERRUPT*)
      while IFS= read -r ctrl; do
        case "$ctrl" in
          *'"subtype":"interrupt"'*)
            printf '{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","result":"Interrupted.","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":5,"output_tokens":2,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"modelUsage":{"claude-e2e":{"contextWindow":200000}}}\n' "$sid" "$turn"
            break
            ;;
        esac
      done
      continue
      ;;
    *WAIT_KILL*)
      while IFS= read -r _; do :; done
      exit 0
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
            WatchLine::Snapshot(snap) => Some(*snap),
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

fn find_need(snap: &WatchSnapshot, kind: WatchNeedKind) -> Option<&WatchNeed> {
    snap.projects
        .iter()
        .flat_map(|p| p.needs.iter())
        .find(|n| n.kind == kind)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watch() {
    let mut sandbox = Sandbox::new();
    sandbox.stage_tool("claude", CLAUDE_STUB);
    let gh_state = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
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
    let server_id_1 = initial.as_ref().and_then(|s| s.server_id.clone());
    let quiet_lines = watcher1.count_quiet(QUIET).await;
    j.guard(
        "same watcher gets snapshot with attended false and stays quiet when idle",
        initial.as_ref().is_some_and(|s| {
            s.format == 1
                && s.server_id.is_some()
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

    j.step("interrupted and killed chats stay out of needs and ready, even on error exit");
    let ws_int_view = create_workstream(&mut j, &client, &project, "Interrupt live chat").await;
    let ws_int = text(&ws_int_view, "/item/id");
    let (sess_int, _, _, mut ev_int) = client
        .start_stage_session_stream(
            ws_int.clone(),
            Stage::Implement,
            "WAIT_INTERRUPT".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start interrupt session");
    client
        .launch_and_converse(sess_int.id.clone())
        .await
        .expect("launch interrupt session");
    let saw_int_running = watcher1
        .next_snapshot(IO, |s| {
            s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_int.as_str()))
        })
        .await
        .is_some();
    client
        .interrupt_session(sess_int.id.clone())
        .await
        .expect("interrupt_session");
    while let Some(ev) = tokio::time::timeout(IO, ev_int.recv())
        .await
        .expect("interrupt turn event")
    {
        if matches!(ev, SessionEvent::TurnDone { .. }) {
            break;
        }
    }
    let after_int = watcher1
        .next_snapshot(IO, |s| {
            !s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_int.as_str()))
        })
        .await;
    let int_state = client
        .list_sessions(ws_int.clone())
        .await
        .expect("list_sessions int")
        .into_iter()
        .find(|s| s.id == sess_int.id)
        .map(|s| s.state);
    let int_cut_by = client
        .get_session_log(sess_int.id.clone())
        .await
        .expect("get_session_log int")
        .into_iter()
        .rev()
        .find_map(|entry| match entry.event {
            SessionEvent::TurnDone {
                cut_by,
                turn_status,
                ..
            } => Some((cut_by, turn_status)),
            _ => None,
        });
    let int_hidden = after_int.as_ref().is_some_and(|s| {
        !s.needs
            .iter()
            .any(|n| n.workstream_id.as_deref() == Some(ws_int.as_str()))
            && !s
                .ready
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_int.as_str()))
    });
    drop(ev_int);

    let ws_int_crash_view =
        create_workstream(&mut j, &client, &project, "Interrupt then error exit").await;
    let ws_int_crash = text(&ws_int_crash_view, "/item/id");
    let (sess_int_crash, _, _, mut ev_int_crash) = client
        .start_stage_session_stream(
            ws_int_crash.clone(),
            Stage::Implement,
            "WAIT_INTERRUPT_CRASH".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start interrupt-crash session");
    client
        .launch_and_converse(sess_int_crash.id.clone())
        .await
        .expect("launch interrupt-crash session");
    let saw_int_crash_running = watcher1
        .next_snapshot(IO, |s| {
            s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_int_crash.as_str()))
        })
        .await
        .is_some();
    client
        .interrupt_session(sess_int_crash.id.clone())
        .await
        .expect("interrupt_session crash");
    let mut saw_crash_exit = false;
    while let Some(ev) = tokio::time::timeout(IO, ev_int_crash.recv())
        .await
        .expect("interrupt-crash event")
    {
        if matches!(
            ev,
            SessionEvent::Exited {
                outcome: ExitOutcome::Crashed,
                ..
            }
        ) {
            saw_crash_exit = true;
            break;
        }
    }
    let after_int_crash = watcher1
        .next_snapshot(IO, |s| {
            !s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_int_crash.as_str()))
        })
        .await;
    let int_crash_state = client
        .list_sessions(ws_int_crash.clone())
        .await
        .expect("list_sessions int_crash")
        .into_iter()
        .find(|s| s.id == sess_int_crash.id)
        .map(|s| s.state);
    let int_crash_hidden = after_int_crash.as_ref().is_some_and(|s| {
        !s.needs
            .iter()
            .any(|n| n.workstream_id.as_deref() == Some(ws_int_crash.as_str()))
            && !s
                .ready
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_int_crash.as_str()))
    });
    drop(ev_int_crash);

    let ws_kill_view = create_workstream(&mut j, &client, &project, "Killed live chat").await;
    let ws_kill = text(&ws_kill_view, "/item/id");
    let (sess_kill, _, _, mut ev_kill) = client
        .start_stage_session_stream(
            ws_kill.clone(),
            Stage::Implement,
            "WAIT_KILL".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start kill session");
    client
        .launch_and_converse(sess_kill.id.clone())
        .await
        .expect("launch kill session");
    let saw_kill_running = watcher1
        .next_snapshot(IO, |s| {
            s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_kill.as_str()))
        })
        .await
        .is_some();
    client
        .kill_session(sess_kill.id.clone())
        .await
        .expect("kill_session");
    let mut saw_kill_exit = false;
    while let Some(ev) = tokio::time::timeout(IO, ev_kill.recv())
        .await
        .expect("kill event")
    {
        if matches!(
            ev,
            SessionEvent::Exited {
                outcome: ExitOutcome::Killed,
                ..
            }
        ) {
            saw_kill_exit = true;
            break;
        }
    }
    let after_kill = watcher1
        .next_snapshot(IO, |s| {
            !s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_kill.as_str()))
        })
        .await;
    let kill_state = client
        .list_sessions(ws_kill.clone())
        .await
        .expect("list_sessions kill")
        .into_iter()
        .find(|s| s.id == sess_kill.id)
        .map(|s| s.state);
    let kill_cut_by = client
        .get_session_log(sess_kill.id.clone())
        .await
        .expect("get_session_log kill")
        .into_iter()
        .rev()
        .find_map(|entry| match entry.event {
            SessionEvent::TurnDone { cut_by, .. } => cut_by,
            _ => None,
        });
    let kill_hidden = after_kill.as_ref().is_some_and(|s| {
        !s.needs
            .iter()
            .any(|n| n.workstream_id.as_deref() == Some(ws_kill.as_str()))
            && !s
                .ready
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_kill.as_str()))
    });
    drop(ev_kill);

    for ws_id in [ws_int, ws_int_crash, ws_kill] {
        client
            .archive_workstream(ws_id, true)
            .await
            .expect("archive helper workstream");
    }

    let user_agents_dir = sandbox.home.join(".claude").join("agents");
    std::fs::create_dir_all(&user_agents_dir).expect("create user agents dir");
    let watch_agent_path = user_agents_dir.join("watch-reviewer.md");
    std::fs::write(
        &watch_agent_path,
        "---\nname: watch-reviewer\ndescription: Watch feed reviewer\n---\nReview changes.\n",
    )
    .expect("write watch-reviewer agent");
    let ws_agent_live = client
        .create_workstream(
            project.clone(),
            "Live agent workstream".into(),
            None,
            WorktreeMode::Isolated,
            None,
            None,
        )
        .await
        .expect("create live agent workstream")
        .item
        .id;
    let (sess_agent, _, _, mut ev_agent) = client
        .start_stage_session_stream(
            ws_agent_live.clone(),
            Stage::Implement,
            "WAIT_KILL".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                agent_key: Some(watch_agent_path.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("start agent session");
    client
        .launch_and_converse(sess_agent.id.clone())
        .await
        .expect("launch agent session");
    let agent_row_id = format!("session:{}", sess_agent.id);
    let live_agent_snap = watcher1
        .next_snapshot(IO, |s| s.running.iter().any(|r| r.id == agent_row_id))
        .await;
    let live_agent_chat_ok = sess_agent.agent_key.is_some()
        && sess_agent.agent_name.as_deref() == Some("watch-reviewer")
        && live_agent_snap.as_ref().is_some_and(|s| {
            s.running.iter().any(|r| {
                r.id == agent_row_id
                    && r.title == "Live agent workstream"
                    && r.workstream_id.as_deref() == Some(ws_agent_live.as_str())
            })
        });
    client
        .kill_session(sess_agent.id.clone())
        .await
        .expect("kill live agent session");
    while let Some(ev) = tokio::time::timeout(IO, ev_agent.recv())
        .await
        .expect("live agent kill event")
    {
        if matches!(ev, SessionEvent::Exited { .. }) {
            break;
        }
    }
    drop(ev_agent);
    client
        .archive_workstream(ws_agent_live, true)
        .await
        .expect("archive live agent workstream");
    let _ = watcher1
        .next_snapshot(IO, |s| !s.running.iter().any(|r| r.id == agent_row_id))
        .await;
    let _ = watcher1.count_quiet(Duration::from_millis(200)).await;

    j.guard(
        "interrupt, interrupt+crash, and kill never appear in needs or ready",
        saw_int_running
            && int_state == Some(SessionState::Running)
            && int_cut_by == Some((Some(CutBy::User), Some("interrupted".to_string())))
            && int_hidden
            && saw_int_crash_running
            && saw_crash_exit
            && int_crash_state == Some(SessionState::Crashed)
            && int_crash_hidden
            && saw_kill_running
            && saw_kill_exit
            && kill_state == Some(SessionState::Killed)
            && kill_cut_by.is_none()
            && kill_hidden,
        json!({
            "sawIntRunning": saw_int_running,
            "intState": int_state.map(|s| s.as_str()),
            "intCutBy": int_cut_by.as_ref().and_then(|(c, _)| c.map(|v| format!("{v:?}"))),
            "intTurnStatus": int_cut_by.as_ref().and_then(|(_, t)| t.clone()),
            "intHidden": int_hidden,
            "sawIntCrashRunning": saw_int_crash_running,
            "sawCrashExit": saw_crash_exit,
            "intCrashState": int_crash_state.map(|s| s.as_str()),
            "intCrashHidden": int_crash_hidden,
            "sawKillRunning": saw_kill_running,
            "sawKillExit": saw_kill_exit,
            "killState": kill_state.map(|s| s.as_str()),
            "killCutByNone": kill_cut_by.is_none(),
            "killHidden": kill_hidden,
        }),
    );

    j.step(
        "rows use workstream title first and append chat title only when duplicated in a section",
    );
    let ws_title_view =
        create_workstream(&mut j, &client, &project, "Omarchy bar multi-server").await;
    let ws_title = text(&ws_title_view, "/item/id");
    let (sess_t1, _, _, ev_t1) = client
        .start_stage_session_stream(
            ws_title.clone(),
            Stage::Implement,
            "WAIT_KILL".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start title session 1");
    client
        .set_session_title(sess_t1.id.clone(), Some("Goal E2E".into()))
        .await
        .expect("set_session_title 1");
    client
        .launch_and_converse(sess_t1.id.clone())
        .await
        .expect("launch title session 1");
    let snap_one_chat = watcher1
        .next_snapshot(IO, |s| {
            s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_title.as_str()))
        })
        .await;
    let one_chat_ok = snap_one_chat.as_ref().is_some_and(|s| {
        let row = s
            .running
            .iter()
            .find(|r| r.workstream_id.as_deref() == Some(ws_title.as_str()));
        let headline_ok = s.projects.iter().any(|p| {
            matches!(
                &p.headline,
                Some(WatchHeadline::Running { title, .. }) if title == "Omarchy bar multi-server"
            )
        });
        row.is_some_and(|r| r.title == "Omarchy bar multi-server" && r.sub_tail == "· Implementing")
            && headline_ok
    });

    let (sess_t2, _, _, ev_t2) = client
        .start_stage_session_stream(
            ws_title.clone(),
            Stage::Implement,
            "WAIT_KILL".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start title session 2");
    client
        .set_session_title(sess_t2.id.clone(), Some("Verify keyboard scroll".into()))
        .await
        .expect("set_session_title 2");
    client
        .launch_and_converse(sess_t2.id.clone())
        .await
        .expect("launch title session 2");
    let snap_two_chats = watcher1
        .next_snapshot(IO, |s| {
            s.running
                .iter()
                .filter(|r| r.workstream_id.as_deref() == Some(ws_title.as_str()))
                .count()
                == 2
        })
        .await;
    let two_chats_ok = snap_two_chats.as_ref().is_some_and(|s| {
        let rows: Vec<_> = s
            .running
            .iter()
            .filter(|r| r.workstream_id.as_deref() == Some(ws_title.as_str()))
            .collect();
        let all_ws_title = rows.iter().all(|r| r.title == "Omarchy bar multi-server");
        let tails: Vec<&str> = rows.iter().map(|r| r.sub_tail.as_str()).collect();
        all_ws_title
            && tails.contains(&"· Implementing · Goal E2E")
            && tails.contains(&"· Implementing · Verify keyboard scroll")
    });

    client
        .kill_session(sess_t1.id.clone())
        .await
        .expect("kill title session 1");
    client
        .kill_session(sess_t2.id.clone())
        .await
        .expect("kill title session 2");
    drop(ev_t1);
    drop(ev_t2);
    let _ = watcher1
        .next_snapshot(IO, |s| {
            !s.running
                .iter()
                .any(|r| r.workstream_id.as_deref() == Some(ws_title.as_str()))
        })
        .await;
    client
        .archive_workstream(ws_title, true)
        .await
        .expect("archive title workstream");
    let _ = watcher1.count_quiet(Duration::from_millis(200)).await;

    j.guard(
        "live workstream rows use workstream title and disambiguate duplicate chats in-section",
        one_chat_ok && two_chats_ok,
        json!({
            "oneChatOk": one_chat_ok,
            "twoChatsOk": two_chats_ok,
        }),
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
    let server_id_2 = snap_fail_2.as_ref().and_then(|s| s.server_id.clone());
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
            && server_id_1.is_some()
            && server_id_1 == server_id_2
            && cleared_merge.is_some(),
        json!({
            "idleStop": idle_stop,
            "serverExited": server_exited,
            "sawNotRunning": down_after_stop.is_some(),
            "sameMergeNeedId": !merge_id_1.is_empty() && merge_id_1 == merge_id_2,
            "sameServerId": server_id_1.is_some() && server_id_1 == server_id_2,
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

    j.step("multi-server merge over ssh handles states, dedup, clock skew, stats, and hosts.json");
    let remote_sandbox = Sandbox::new();
    remote_sandbox.stage_tool("claude", CLAUDE_STUB);
    let remote_repo_demo = remote_sandbox.fixture_repo("demo", &[("README.md", "# remote demo\n")]);
    let remote_repo_shoe = remote_sandbox.fixture_repo("shoebox", &[("README.md", "# shoebox\n")]);
    let remote_server = Server::start(&remote_sandbox).await;
    let remote_client = remote_server.client();
    let remote_demo =
        onboard_and_import(&mut j, &remote_client, &remote_sandbox, &remote_repo_demo).await;
    let remote_demo_ws =
        create_workstream(&mut j, &remote_client, &remote_demo, "Remote demo work").await;
    j.alias(text(&remote_demo_ws, "/item/id"), "$WS_REMOTE_DEMO");
    let remote_shoe =
        onboard_and_import(&mut j, &remote_client, &remote_sandbox, &remote_repo_shoe).await;
    let remote_ws_view =
        create_workstream(&mut j, &remote_client, &remote_shoe, "Remote ask").await;
    let remote_ws = text(&remote_ws_view, "/item/id");
    j.alias(&remote_ws, "$WS_REMOTE_WATCH");
    let (s_remote, _, _, mut ev_remote) = remote_client
        .start_stage_session_stream(
            remote_ws.clone(),
            Stage::Implement,
            "ASK_PERMISSION remote ask".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start remote ask");
    remote_client
        .set_session_title(s_remote.id.clone(), Some("Remote chat title".into()))
        .await
        .expect("set remote session title");
    remote_client
        .launch_and_converse(s_remote.id.clone())
        .await
        .expect("launch remote ask");

    let no_server_sandbox = Sandbox::new();
    let signin_count_path = sandbox.root.join("signin-count");
    let bad_args_path = sandbox.root.join("ssh-bad-args");
    let sh_path = |p: &std::path::Path| p.to_string_lossy().replace('\\', "/");
    let skew_now_ms = (hyprlayer_core::store::now_ms() + 7_200_000.0) as i64;
    let skew_ask_ms = skew_now_ms - 1_800_000;
    let skew_line = format!(
        r#"{{"kind":"snapshot","format":1,"serverId":"skew-srv-1","serverVersion":"0.10.7","serverNow":{skew_now_ms},"startedAt":{skew_ask_ms},"attended":false,"notify":true,"totalProjects":1,"projects":[{{"path":"/srv/clockwork","name":"clockwork","lastActiveAt":{skew_ask_ms},"headline":{{"kind":"need","needKind":"question","title":"Skew ask","since":{skew_ask_ms}}},"needs":[{{"id":"q:skew:1","kind":"question","title":"Skew ask","since":{skew_ask_ms},"workstreamId":"ws-skew","target":{{"kind":"session","sessionId":"s-skew"}}}}],"running":[],"queue":{{"planned":0,"merging":0,"stopped":false,"front":null}}}}]}}"#
    );
    let remote_home = remote_sandbox.root.join("watch-home");
    let remote_version_dir = remote_home.join(".hyprlayer/server/0.10.7");
    std::fs::create_dir_all(&remote_version_dir).expect("create remote server dir");
    remote_sandbox.write_script(
        &remote_version_dir.join("hyprlayer-server"),
        &format!(
            "#!/bin/sh\nexec env -u HYPRLAYER_AGENT_TOKEN HYPRLAYER_APP_CONFIG_DIR='{}' HYPRLAYER_APP_DATA_DIR='{}' HYPRLAYER_APP_LOG_DIR='{}' '{}' \"$@\"\n",
            sh_path(&remote_sandbox.app_config),
            sh_path(&remote_sandbox.app_data),
            sh_path(&remote_sandbox.logs),
            sh_path(server_binary()),
        ),
    );
    let ssh_script = format!(
        r#"#!/bin/sh
dest=""
saw_alive=0
saw_batch=0
skip_next=0
for a in "$@"; do
  if [ "$skip_next" = 1 ]; then
    case "$a" in
      ServerAliveInterval=15) saw_alive=1 ;;
      BatchMode=yes) saw_batch=1 ;;
    esac
    skip_next=0
    continue
  fi
  case "$a" in
    -G) exit 255 ;;
    *ProxyCommand*|*bad*) echo "invalid-dest:$a" >> '{bad_args}' ;;
    -o|-F|-p|-i|-l) skip_next=1 ;;
    -*) ;;
    *)
      if [ -z "$dest" ]; then
        dest="$a"
      else
        case "$a" in
          *relay*) echo "relay-forbidden" >> '{bad_args}' ;;
        esac
      fi
      ;;
  esac
done
if [ "$saw_alive" != 1 ]; then echo "missing-alive" >> '{bad_args}'; fi
if [ "$(uname -s 2>/dev/null || echo win)" != MINGW* ] && [ "$(uname -s 2>/dev/null || echo win)" != MSYS* ] && [ "$saw_batch" != 1 ]; then
  case "$(uname -s 2>/dev/null)" in
    Linux|Darwin) echo "missing-batch" >> '{bad_args}' ;;
  esac
fi
case "$dest" in
  host-live)
    case "$(uname -s 2>/dev/null)" in
      Linux|Darwin) export HOME='{remote_home}'; exec /bin/sh -c "$a" ;;
    esac
    exec env -u HYPRLAYER_AGENT_TOKEN HYPRLAYER_APP_CONFIG_DIR='{remote_cfg}' HYPRLAYER_APP_DATA_DIR='{remote_data}' HYPRLAYER_APP_LOG_DIR='{remote_logs}' '{srv_bin}' watch --json
    ;;
  host-same)
    exec env -u HYPRLAYER_AGENT_TOKEN HYPRLAYER_APP_CONFIG_DIR='{local_cfg}' HYPRLAYER_APP_DATA_DIR='{local_data}' HYPRLAYER_APP_LOG_DIR='{local_logs}' '{srv_bin}' watch --json
    ;;
  host-not-running)
    exec env -u HYPRLAYER_AGENT_TOKEN HYPRLAYER_APP_CONFIG_DIR='{nosrv_cfg}' HYPRLAYER_APP_DATA_DIR='{nosrv_data}' HYPRLAYER_APP_LOG_DIR='{nosrv_logs}' '{srv_bin}' watch --json
    ;;
  host-signin)
    echo 1 >> '{signin_count}'
    echo 'Permission denied (publickey).' >&2
    exit 255
    ;;
  host-old)
    echo "unknown command 'watch'" >&2
    exit 2
    ;;
  host-offline)
    echo 'ssh: connect to host host-offline port 22: Connection refused' >&2
    exit 255
    ;;
  host-skew)
    printf '%s\n' '{skew_line}'
    while IFS= read -r _; do :; done
    exit 0
    ;;
  host-endless)
    dd if=/dev/zero bs=65536 count=80 2>/dev/null | tr '\0' 'a'
    while IFS= read -r _; do :; done
    exit 0
    ;;
  *)
    echo 'ssh: connect to host unknown port 22: Connection refused' >&2
    exit 255
    ;;
esac
"#,
        bad_args = sh_path(&bad_args_path),
        remote_home = sh_path(&remote_home),
        remote_cfg = sh_path(&remote_sandbox.app_config),
        remote_data = sh_path(&remote_sandbox.app_data),
        remote_logs = sh_path(&remote_sandbox.logs),
        local_cfg = sh_path(&sandbox.app_config),
        local_data = sh_path(&sandbox.app_data),
        local_logs = sh_path(&sandbox.logs),
        nosrv_cfg = sh_path(&no_server_sandbox.app_config),
        nosrv_data = sh_path(&no_server_sandbox.app_data),
        nosrv_logs = sh_path(&no_server_sandbox.logs),
        srv_bin = sh_path(server_binary()),
        signin_count = sh_path(&signin_count_path),
        skew_line = skew_line,
    );
    let fake_ssh_bin = sandbox.write_script(&sandbox.root.join("watch-ssh"), &ssh_script);

    let hosts_path = sandbox.app_config.join("hosts.json");
    std::fs::write(
        &hosts_path,
        serde_json::to_string_pretty(&json!({
            "hosts": [
                { "destination": "host-live", "label": "loft" },
                { "destination": "host-live", "label": "loft-dup" },
                { "destination": "host-same", "label": "self-alias" },
                { "destination": "-oProxyCommand=evil", "label": "bad-opt" },
                { "destination": "bad host", "label": "bad-space" },
                { "destination": "bad\u{0007}host", "label": "bad-ctrl" },
                { "destination": "host-signin", "label": "vault" },
                { "destination": "host-old", "label": "barn" },
                { "destination": "host-offline", "label": "attic" },
                { "destination": "host-not-running", "label": "spare" },
                { "destination": "host-skew", "label": "clocky" },
                { "destination": "host-endless", "label": "endless" }
            ]
        }))
        .expect("serialize hosts.json"),
    )
    .expect("write hosts.json");

    let (open_tx, open_rx) = tokio::sync::watch::channel(false);
    let (_retry_tx, retry_rx) = tokio::sync::watch::channel(0u64);
    let (merged_tx, mut merged_rx) = mpsc::channel::<WatchLine>(128);
    let merge_paths = AppPaths {
        config: sandbox.app_config.clone(),
        data: sandbox.app_data.clone(),
        log: sandbox.logs.clone(),
    };
    let merge_ssh = SshSetup {
        program: fake_ssh_bin,
        askpass: None,
        socket_dir: sandbox.root.join("watch-ssh-sock"),
        control_dir: None,
        prompt_timeout: Duration::from_secs(10),
    };
    let merge_task = tokio::spawn(stream_all_with_ssh(
        merge_paths,
        merge_ssh,
        open_rx,
        retry_rx,
        merged_tx,
    ));

    let next_merged_snap = async |rx: &mut mpsc::Receiver<WatchLine>,
                                  pred: fn(&WatchSnapshot) -> bool|
           -> Option<WatchSnapshot> {
        let deadline = tokio::time::Instant::now() + IO;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return None;
            }
            match tokio::time::timeout(rem, rx.recv()).await {
                Ok(Some(WatchLine::Snapshot(snap))) if pred(&snap) => return Some(*snap),
                Ok(Some(_)) => continue,
                _ => return None,
            }
        }
    };

    let all_ready = next_merged_snap(&mut merged_rx, |s| {
        let has_state = |id: &str, st: WatchServerState| {
            s.servers.iter().any(|srv| srv.id == id && srv.state == st)
        };
        has_state("local", WatchServerState::Connected)
            && has_state("host-live", WatchServerState::Connected)
            && has_state("host-signin", WatchServerState::SignIn)
            && has_state("host-old", WatchServerState::UpdateNeeded)
            && has_state("host-offline", WatchServerState::Offline)
            && has_state("host-not-running", WatchServerState::NotRunning)
            && has_state("host-skew", WatchServerState::Connected)
            && has_state("host-endless", WatchServerState::Offline)
            && !s.servers.iter().any(|srv| srv.id == "host-same")
            && !s
                .servers
                .iter()
                .any(|srv| srv.id.starts_with('-') || srv.id.contains("bad"))
            && s.projects
                .iter()
                .any(|p| p.name == "shoebox" && p.needs.iter().any(|n| n.title == "Remote ask"))
            && s.projects
                .iter()
                .any(|p| p.name == "clockwork" && !p.needs.is_empty())
    })
    .await;

    tokio::time::sleep(Duration::from_millis(1200)).await;
    let signin_tries = std::fs::read_to_string(&signin_count_path)
        .unwrap_or_default()
        .lines()
        .count();
    let bad_args = std::fs::read_to_string(&bad_args_path).unwrap_or_default();
    let no_server_started = !no_server_sandbox.socket().exists();

    let merge_checks_ok = all_ready.as_ref().is_some_and(|s| {
        let unique_servers = s.servers.len() == 8;
        let clockwork_first = s
            .projects
            .first()
            .is_some_and(|p| p.name == "clockwork" && p.show_server);
        let clockwork_age_ok = s
            .projects
            .first()
            .and_then(|p| p.needs.first())
            .and_then(|n| n.since)
            .is_some_and(|since| {
                let age_ms = s.server_now - since;
                age_ms > 1_200_000.0 && age_ms < 2_400_000.0
            });
        let local_beta_hides_server = s
            .projects
            .iter()
            .find(|p| p.server_id.as_deref() == Some("local") && p.name == "beta")
            .is_some_and(|p| !p.show_server);
        let local_demo_shows_server = s
            .projects
            .iter()
            .find(|p| p.server_id.as_deref() == Some("local") && p.name == "demo")
            .is_some_and(|p| p.show_server);
        let remote_demo_shows_server = s
            .projects
            .iter()
            .find(|p| p.server_id.as_deref() == Some("host-live") && p.name == "demo")
            .is_some_and(|p| p.show_server);
        let rollup_ok =
            s.rollup.needs == 2 && s.rollup.collapsed_projects == s.projects.len() as u32;
        unique_servers
            && clockwork_first
            && clockwork_age_ok
            && local_beta_hides_server
            && local_demo_shows_server
            && remote_demo_shows_server
            && rollup_ok
    });

    let _ = open_tx.send(true);
    let mut got_local_stats = false;
    let mut got_remote_stats = false;
    let stats_deadline = tokio::time::Instant::now() + IO;
    while (!got_local_stats || !got_remote_stats) && tokio::time::Instant::now() < stats_deadline {
        let rem = stats_deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Ok(Some(WatchLine::ServerStats {
            server_id,
            stats,
            display,
        })) = tokio::time::timeout(rem, merged_rx.recv()).await
        {
            if server_id == "local" && stats.cpus > 0 && !display.row_summary.is_empty() {
                got_local_stats = true;
            }
            if server_id == "host-live" && stats.cpus > 0 && !display.row_summary.is_empty() {
                got_remote_stats = true;
            }
        }
    }
    let _ = open_tx.send(false);

    remote_client
        .respond_permission(s_remote.id.clone(), "req-same".into(), true, None)
        .await
        .expect("answer remote ask");
    while let Some(ev) = tokio::time::timeout(IO, ev_remote.recv())
        .await
        .expect("remote turn done")
    {
        if matches!(ev, SessionEvent::TurnDone { .. }) {
            break;
        }
    }
    drop(ev_remote);
    let remote_cleared = next_merged_snap(&mut merged_rx, |s| {
        s.projects
            .iter()
            .find(|p| p.name == "shoebox")
            .is_some_and(|p| p.needs.is_empty())
    })
    .await
    .is_some();

    let remote_stopped = remote_server.shutdown(&remote_client).await;
    let remote_dropped = next_merged_snap(&mut merged_rx, |s| {
        s.servers
            .iter()
            .any(|srv| srv.id == "host-live" && srv.state == WatchServerState::NotRunning)
            && !s
                .projects
                .iter()
                .any(|p| p.server_id.as_deref() == Some("host-live"))
    })
    .await
    .is_some();

    std::fs::write(&hosts_path, "{broken json").expect("write damaged hosts.json");
    tokio::time::sleep(Duration::from_millis(2400)).await;
    let damaged_untouched =
        std::fs::read_to_string(&hosts_path).ok().as_deref() == Some("{broken json");

    std::fs::write(
        &hosts_path,
        serde_json::to_string_pretty(&json!({
            "hosts": [
                { "destination": "host-live", "label": "loft" }
            ]
        }))
        .expect("serialize trimmed hosts.json"),
    )
    .expect("write trimmed hosts.json");
    let removed_skew = next_merged_snap(&mut merged_rx, |s| {
        s.servers.len() == 2
            && !s.servers.iter().any(|srv| srv.id == "host-skew")
            && !s.projects.iter().any(|p| p.name == "clockwork")
    })
    .await
    .is_some();

    drop(merged_rx);
    let _ = tokio::time::timeout(IO, merge_task).await;

    let now = 1_700_000_000_000.0;
    let ten_sources: Vec<WatchSourceInput> = (0..10)
        .map(|i| WatchSourceInput {
            id: if i == 0 {
                "local".into()
            } else {
                format!("host-{i}")
            },
            name: if i == 0 {
                "This machine".into()
            } else {
                format!("srv-{i}")
            },
            local: i == 0,
            state: if i == 9 {
                WatchServerState::Offline
            } else {
                WatchServerState::Connected
            },
            snapshot: Some(WatchSnapshot {
                format: 1,
                server_id: Some(format!("sid-{i}")),
                server_version: "0.10.7".into(),
                server_now: now,
                started_at: now - 60_000.0,
                attended: false,
                notify: true,
                total_projects: 1,
                rollup: Default::default(),
                servers: Vec::new(),
                needs: Vec::new(),
                running: Vec::new(),
                ready: Vec::new(),
                projects: vec![WatchProject {
                    server_id: None,
                    server_name: None,
                    show_server: false,
                    path: format!("/p/{i}"),
                    name: format!("proj-{i}"),
                    key: String::new(),
                    display_name: String::new(),
                    server_tag: String::new(),
                    sub: String::new(),
                    running_label: String::new(),
                    has_need: false,
                    expandable: false,
                    headline_kind: None,
                    headline_since: None,
                    last_active_at: Some(now - (i as f64) * 1000.0),
                    headline: None,
                    needs: vec![WatchNeed {
                        id: format!("n-{i}"),
                        kind: WatchNeedKind::Question,
                        label: String::new(),
                        title: format!("Ask {i}"),
                        chat_title: None,
                        since: Some(now - (10 - i) as f64 * 10_000.0),
                        workstream_id: None,
                        target: NoticeAbout::Session {
                            session_id: format!("s-{i}"),
                        },
                    }],
                    running: Vec::new(),
                    ready: Vec::new(),
                    queue: WatchQueue::default(),
                }],
            }),
            received_at_ms: Some(now),
        })
        .collect();
    let ten_merged = merge_snapshots(&ten_sources, now);
    let ten_hosts_ok = ten_merged.servers.len() == 10
        && ten_merged.projects.len() == 9
        && !ten_merged.projects.iter().any(|p| p.name == "proj-9")
        && ten_merged.rollup.collapsed_projects == 8
        && ten_merged.rollup.needs == 9
        && ten_merged.rollup.collapsed_needs == 5
        && ten_merged.rollup.needs_collapsed_note == "All 9"
        && ten_merged.needs.len() == 9
        && ten_merged.needs.iter().all(|n| {
            n.click_target.as_ref().is_some_and(|ct| {
                ct.server_id == n.server_id.as_deref().unwrap_or("")
                    && matches!(ct.target, WatchTargetKind::Session { .. })
            })
        })
        && ten_merged.servers.iter().all(|s| {
            s.click_target
                .as_ref()
                .is_some_and(|ct| ct.server_id == s.id && ct.target == WatchTargetKind::Server)
        });

    let layout_b_built = build_snapshot(WatchInput {
        server_id: Some("sid-local".into()),
        server_version: "0.10.7".into(),
        server_now: now,
        started_at: now - 60_000.0,
        attended: false,
        notify: true,
        projects: vec![WatchProjectInput {
            path: "/p/demo".into(),
            name: "demo".into(),
            last_active_at: Some(now - 5_000.0),
            sitting_lead: None,
            queue: vec![WatchQueueItem {
                id: "q-1".into(),
                workstream_id: Some("ws-q".into()),
                title: "Next queued task".into(),
                state: LeadQueueState::Queued,
            }],
            merge_lines: Vec::new(),
        }],
        workstreams: Default::default(),
        sessions: Vec::new(),
        pty_agents: Vec::new(),
        recent_workstreams: vec![
            WatchRecentWorkstream {
                workstream_id: "ws-open-pr".into(),
                project_path: "/p/demo".into(),
                title: "Open PR workstream".into(),
                pr_number: Some(804),
                observed_pr: Some(ObservedPr {
                    number: 804,
                    state: PrState::Open,
                }),
                updated_at: now - 10_000.0,
                latest_session_id: None,
                latest_session_title: None,
                latest_session_state: None,
                latest_session_ended_at: None,
                latest_session_event_at: None,
                person_stopped: false,
                has_turn_done: false,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-finished".into(),
                project_path: "/p/demo".into(),
                title: "Finished turn".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-fin".into()),
                latest_session_title: Some("Goal E2E".into()),
                latest_session_state: Some(SessionState::Idle),
                latest_session_ended_at: None,
                latest_session_event_at: Some(now - 15_000.0),
                person_stopped: false,
                has_turn_done: true,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-person-stopped".into(),
                project_path: "/p/demo".into(),
                title: "Stopped by person".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-stop1".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Idle),
                latest_session_ended_at: None,
                latest_session_event_at: Some(now - 12_000.0),
                person_stopped: true,
                has_turn_done: true,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-cut-turn".into(),
                project_path: "/p/demo".into(),
                title: "Cut turn".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-stop2".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Idle),
                latest_session_ended_at: None,
                latest_session_event_at: Some(now - 11_000.0),
                person_stopped: false,
                has_turn_done: true,
                last_turn_stopped: true,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-interrupted".into(),
                project_path: "/p/demo".into(),
                title: "Interrupted session".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-int".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Interrupted),
                latest_session_ended_at: Some(now - 10_000.0),
                latest_session_event_at: Some(now - 10_000.0),
                person_stopped: false,
                has_turn_done: true,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-merged-pr".into(),
                project_path: "/p/demo".into(),
                title: "Merged PR".into(),
                pr_number: Some(790),
                observed_pr: Some(ObservedPr {
                    number: 790,
                    state: PrState::Merged,
                }),
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-merged".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Completed),
                latest_session_ended_at: Some(now - 9_000.0),
                latest_session_event_at: Some(now - 9_000.0),
                person_stopped: false,
                has_turn_done: true,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-closed-pr".into(),
                project_path: "/p/demo".into(),
                title: "Closed PR".into(),
                pr_number: Some(791),
                observed_pr: Some(ObservedPr {
                    number: 791,
                    state: PrState::Closed,
                }),
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-closed".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Completed),
                latest_session_ended_at: Some(now - 8_000.0),
                latest_session_event_at: Some(now - 8_000.0),
                person_stopped: false,
                has_turn_done: true,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-person-stopped-crashed".into(),
                project_path: "/p/demo".into(),
                title: "Person stopped then crashed".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-stop-crash".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Crashed),
                latest_session_ended_at: Some(now - 7_500.0),
                latest_session_event_at: Some(now - 7_500.0),
                person_stopped: true,
                has_turn_done: false,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-cut-turn-crashed".into(),
                project_path: "/p/demo".into(),
                title: "Interrupted turn then crashed".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-cut-crash".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Crashed),
                latest_session_ended_at: Some(now - 7_400.0),
                latest_session_event_at: Some(now - 7_400.0),
                person_stopped: false,
                has_turn_done: true,
                last_turn_stopped: true,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-merged-pr-crashed".into(),
                project_path: "/p/demo".into(),
                title: "Merged PR with crashed chat".into(),
                pr_number: Some(792),
                observed_pr: Some(ObservedPr {
                    number: 792,
                    state: PrState::Merged,
                }),
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-merged-crash".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Crashed),
                latest_session_ended_at: Some(now - 7_300.0),
                latest_session_event_at: Some(now - 7_300.0),
                person_stopped: false,
                has_turn_done: false,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-closed-pr-spawn-failed".into(),
                project_path: "/p/demo".into(),
                title: "Closed PR with spawn failure".into(),
                pr_number: Some(793),
                observed_pr: Some(ObservedPr {
                    number: 793,
                    state: PrState::Closed,
                }),
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-closed-spawn".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::SpawnFailed),
                latest_session_ended_at: Some(now - 7_200.0),
                latest_session_event_at: Some(now - 7_200.0),
                person_stopped: false,
                has_turn_done: false,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-failed-turn-idle".into(),
                project_path: "/p/demo".into(),
                title: "Failed turn still alive".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-fail-turn".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Running),
                latest_session_ended_at: None,
                latest_session_event_at: Some(now - 7_100.0),
                person_stopped: false,
                has_turn_done: true,
                last_turn_stopped: false,
                last_turn_failed: true,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-crashed-expired".into(),
                project_path: "/p/demo".into(),
                title: "Old crashed session".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - FAILED_WINDOW_MS - 120_000.0,
                latest_session_id: Some("sess-old-crash".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::Crashed),
                latest_session_ended_at: Some(now - FAILED_WINDOW_MS - 60_000.0),
                latest_session_event_at: Some(now - FAILED_WINDOW_MS - 60_000.0),
                person_stopped: false,
                has_turn_done: false,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-crashed".into(),
                project_path: "/p/demo".into(),
                title: "Crashed session".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-crash".into()),
                latest_session_title: Some("Crash chat title".into()),
                latest_session_state: Some(SessionState::Crashed),
                latest_session_ended_at: Some(now - 7_000.0),
                latest_session_event_at: Some(now - 7_000.0),
                person_stopped: false,
                has_turn_done: false,
                last_turn_stopped: false,
                last_turn_failed: true,
            },
            WatchRecentWorkstream {
                workstream_id: "ws-spawn-failed".into(),
                project_path: "/p/demo".into(),
                title: "Spawn failed session".into(),
                pr_number: None,
                observed_pr: None,
                updated_at: now - 20_000.0,
                latest_session_id: Some("sess-spawn".into()),
                latest_session_title: None,
                latest_session_state: Some(SessionState::SpawnFailed),
                latest_session_ended_at: Some(now - 6_000.0),
                latest_session_event_at: Some(now - 6_000.0),
                person_stopped: false,
                has_turn_done: false,
                last_turn_stopped: false,
                last_turn_failed: false,
            },
        ],
    })
    .snapshot;
    let ready_ids: Vec<&str> = layout_b_built
        .ready
        .iter()
        .filter_map(|r| r.workstream_id.as_deref())
        .collect();
    let need_ws_ids: Vec<&str> = layout_b_built
        .needs
        .iter()
        .filter_map(|n| n.workstream_id.as_deref())
        .collect();
    let ready_and_targets_ok = ready_ids == vec!["ws-open-pr", "ws-finished"]
        && layout_b_built.ready[1].title == "Finished turn"
        && need_ws_ids == vec!["ws-crashed", "ws-spawn-failed"]
        && layout_b_built.needs[0].title == "Crashed session"
        && layout_b_built
            .needs
            .iter()
            .all(|n| n.kind == Some(WatchNeedKind::SessionFailed) && n.detail == "Failed")
        && matches!(
            layout_b_built.needs[0].click_target.as_ref().map(|c| &c.target),
            Some(WatchTargetKind::Session { session_id }) if session_id == "sess-crash"
        )
        && matches!(
            layout_b_built.needs[1].click_target.as_ref().map(|c| &c.target),
            Some(WatchTargetKind::Session { session_id }) if session_id == "sess-spawn"
        )
        && matches!(
            layout_b_built.ready[0].click_target.as_ref().map(|c| &c.target),
            Some(WatchTargetKind::Workstream { workstream_id }) if workstream_id == "ws-open-pr"
        )
        && matches!(
            layout_b_built.ready[1].click_target.as_ref().map(|c| &c.target),
            Some(WatchTargetKind::Session { session_id }) if session_id == "sess-fin"
        )
        && matches!(
            layout_b_built.projects[0].queue.click_target.as_ref().map(|c| &c.target),
            Some(WatchTargetKind::Queue { project_path, queue_item_id, .. })
                if project_path == "/p/demo" && queue_item_id.as_deref() == Some("q-1")
        );

    let mk_session = |id: &str,
                      ws_id: &str,
                      stage: Stage,
                      state: SessionState,
                      working: bool,
                      title: Option<&str>,
                      lead: bool,
                      started_at: f64| Session {
        id: id.into(),
        workstream_id: ws_id.into(),
        stage,
        harness: Harness::Claude,
        provider_session_id: None,
        cwd: "/p/app".into(),
        state,
        model: None,
        cost_usd: None,
        started_at,
        ended_at: None,
        exit_summary: None,
        title: title.map(str::to_string),
        preview: None,
        archived_at: None,
        working,
        last_active_at: Some(started_at),
        goal: None,
        origin: SessionOrigin::User,
        parent_session_id: None,
        effort: None,
        requested_permission_mode: None,
        permission_mode: None,
        lead,
        agent_key: None,
        agent_name: None,
        agent_exists: None,
        permission_mode_origin: None,
        agent_helpers: None,
        allow_network: false,
    };

    let mut title_ws_map = std::collections::HashMap::new();
    title_ws_map.insert(
        "ws-pty".to_string(),
        WatchWorkstreamMeta {
            project_path: "/p/app".into(),
            title: "Build release pipeline".into(),
            lead: false,
        },
    );
    title_ws_map.insert(
        "ws-empty".to_string(),
        WatchWorkstreamMeta {
            project_path: "/p/app".into(),
            title: "   ".into(),
            lead: false,
        },
    );
    title_ws_map.insert(
        "ws-lead".to_string(),
        WatchWorkstreamMeta {
            project_path: "/p/app".into(),
            title: "Lead worktree".into(),
            lead: true,
        },
    );

    let title_local_snap = build_snapshot(WatchInput {
        server_id: Some("sid-local-titles".into()),
        server_version: "0.10.7".into(),
        server_now: now,
        started_at: now - 60_000.0,
        attended: false,
        notify: true,
        projects: vec![WatchProjectInput {
            path: "/p/app".into(),
            name: "hyprlayer".into(),
            last_active_at: Some(now - 1_000.0),
            sitting_lead: Some("s-lead".into()),
            queue: Vec::new(),
            merge_lines: Vec::new(),
        }],
        workstreams: title_ws_map,
        sessions: vec![
            WatchSessionInput {
                session: mk_session(
                    "s-three-1",
                    "ws-three",
                    Stage::Implement,
                    SessionState::Running,
                    true,
                    Some("Goal E2E"),
                    false,
                    now - 90_000.0,
                ),
                workstream_title: "Multi-server status feed".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 90_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: mk_session(
                    "s-three-2",
                    "ws-three",
                    Stage::Validate,
                    SessionState::Running,
                    true,
                    Some("Verify scroll gutter"),
                    false,
                    now - 80_000.0,
                ),
                workstream_title: "Multi-server status feed".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 80_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: mk_session(
                    "s-three-3",
                    "ws-three",
                    Stage::Plan,
                    SessionState::Running,
                    true,
                    Some("Multi-server status feed"),
                    false,
                    now - 70_000.0,
                ),
                workstream_title: "Multi-server status feed".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 70_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: mk_session(
                    "s-cross-need",
                    "ws-cross",
                    Stage::Implement,
                    SessionState::AwaitingPermission,
                    true,
                    Some("Cross ask chat"),
                    false,
                    now - 60_000.0,
                ),
                workstream_title: "Cross-section workstream".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 60_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: mk_session(
                    "s-cross-run",
                    "ws-cross",
                    Stage::Validate,
                    SessionState::Running,
                    true,
                    Some("Cross run chat"),
                    false,
                    now - 50_000.0,
                ),
                workstream_title: "Cross-section workstream".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 50_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: mk_session(
                    "s-empty",
                    "ws-empty",
                    Stage::Research,
                    SessionState::Running,
                    true,
                    Some("Fallback chat title"),
                    false,
                    now - 40_000.0,
                ),
                workstream_title: "   ".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 40_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: mk_session(
                    "s-lead",
                    "ws-lead",
                    Stage::General,
                    SessionState::Running,
                    true,
                    Some("Triage release blockers"),
                    true,
                    now - 30_000.0,
                ),
                workstream_title: "Lead worktree".into(),
                workstream_lead: true,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 30_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: mk_session(
                    "s-shared-local",
                    "ws-shared",
                    Stage::Implement,
                    SessionState::Running,
                    true,
                    Some("Local shared chat"),
                    false,
                    now - 20_000.0,
                ),
                workstream_title: "Shared workstream across hosts".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 20_000.0),
                open_ask: None,
            },
            WatchSessionInput {
                session: {
                    let mut s = mk_session(
                        "s-agent-chat",
                        "ws-agent",
                        Stage::Implement,
                        SessionState::Running,
                        true,
                        Some("Audit OAuth scopes"),
                        false,
                        now - 18_000.0,
                    );
                    s.agent_key = Some("security-reviewer".into());
                    s.agent_name = Some("Security Reviewer".into());
                    s
                },
                workstream_title: "OAuth login flow".into(),
                workstream_lead: false,
                project_path: "/p/app".into(),
                turn_started_at: Some(now - 18_000.0),
                open_ask: None,
            },
        ],
        pty_agents: vec![WatchPtyInput {
            agent: PtyAgent {
                terminal_id: "term-1".into(),
                workstream_id: "ws-pty".into(),
                engine_id: "codex".into(),
                state: PtyAgentState::AwaitingQuestion,
                provider_session_id: None,
                activity: None,
                actions: None,
                last_reply: None,
                last_reply_stale: false,
                spawned_by: None,
                hooked: true,
                title: Some("Terminal chat name".into()),
                status: PtyAgentStatus::default(),
                turn_started_at: Some(now - 10_000.0),
                tasks: None,
                stage: Some(Stage::Ship),
            },
            ask_seq: 1,
            last_turn_at: Some(now - 10_000.0),
        }],
        recent_workstreams: Vec::new(),
    })
    .snapshot;

    let title_remote_snap = build_snapshot(WatchInput {
        server_id: Some("sid-remote-titles".into()),
        server_version: "0.10.7".into(),
        server_now: now,
        started_at: now - 60_000.0,
        attended: false,
        notify: true,
        projects: vec![WatchProjectInput {
            path: "/p/app".into(),
            name: "hyprlayer".into(),
            last_active_at: Some(now - 1_000.0),
            sitting_lead: None,
            queue: Vec::new(),
            merge_lines: Vec::new(),
        }],
        workstreams: Default::default(),
        sessions: vec![WatchSessionInput {
            session: mk_session(
                "s-shared-remote",
                "ws-shared",
                Stage::Implement,
                SessionState::Running,
                true,
                Some("Remote shared chat"),
                false,
                now - 15_000.0,
            ),
            workstream_title: "Shared workstream across hosts".into(),
            workstream_lead: false,
            project_path: "/p/app".into(),
            turn_started_at: Some(now - 15_000.0),
            open_ask: None,
        }],
        pty_agents: Vec::new(),
        recent_workstreams: Vec::new(),
    })
    .snapshot;

    let title_merged = merge_snapshots(
        &[
            WatchSourceInput {
                id: "local".into(),
                name: "This machine".into(),
                local: true,
                state: WatchServerState::Connected,
                snapshot: Some(title_local_snap),
                received_at_ms: Some(now),
            },
            WatchSourceInput {
                id: "loft".into(),
                name: "loft".into(),
                local: false,
                state: WatchServerState::Connected,
                snapshot: Some(title_remote_snap),
                received_at_ms: Some(now),
            },
        ],
        now,
    );

    let find_run = |id_part: &str| title_merged.running.iter().find(|r| r.id.contains(id_part));
    let find_need_id = |id_part: &str| title_merged.needs.iter().find(|n| n.id.contains(id_part));
    let titles_and_disambiguation_ok = live_agent_chat_ok
        && find_run("s-three-1").is_some_and(|r| {
            r.title == "Multi-server status feed"
                && r.sub_tail == "on this machine · Implementing · Goal E2E"
        })
        && find_run("s-three-2").is_some_and(|r| {
            r.title == "Multi-server status feed"
                && r.sub_tail == "on this machine · Validating · Verify scroll gutter"
        })
        && find_run("s-three-3").is_some_and(|r| {
            r.title == "Multi-server status feed" && r.sub_tail == "on this machine · Planning"
        })
        && find_need_id("s-cross-need").is_some_and(|n| {
            n.title == "Cross-section workstream"
                && n.sub_tail == "on this machine · Needs approval"
        })
        && find_run("s-cross-run").is_some_and(|r| {
            r.title == "Cross-section workstream" && r.sub_tail == "on this machine · Validating"
        })
        && find_run("s-empty").is_some_and(|r| {
            r.title == "Fallback chat title" && r.sub_tail == "on this machine · Research"
        })
        && find_run("s-lead").is_some_and(|r| {
            r.title == "Lead Engineer" && r.sub_tail == "on this machine · Working"
        })
        && find_need_id("term-1").is_some_and(|n| {
            n.title == "Build release pipeline" && n.sub_tail == "on this machine · Question"
        })
        && find_run("s-shared-local").is_some_and(|r| {
            r.title == "Shared workstream across hosts"
                && r.sub_tail == "on this machine · Implementing"
        })
        && find_run("s-shared-remote").is_some_and(|r| {
            r.title == "Shared workstream across hosts" && r.sub_tail == "on loft · Implementing"
        })
        && find_run("s-agent-chat").is_some_and(|r| {
            r.title == "OAuth login flow" && r.sub_tail == "on this machine · Implementing"
        })
        && matches!(
            title_merged.projects.first().and_then(|p| p.headline.as_ref()),
            Some(WatchHeadline::Need { title, .. }) if title == "Cross-section workstream"
        );

    j.guard(
        "multi-server merge covers states, dedup, clock skew, stats, live edits, and 10-host rollup",
        all_ready.is_some()
            && merge_checks_ok
            && signin_tries == 1
            && bad_args.is_empty()
            && no_server_started
            && got_local_stats
            && got_remote_stats
            && remote_cleared
            && remote_stopped.status.success()
            && remote_dropped
            && damaged_untouched
            && removed_skew
            && ten_hosts_ok
            && ready_and_targets_ok
            && titles_and_disambiguation_ok,
        json!({
            "allReady": all_ready.is_some(),
            "mergeChecksOk": merge_checks_ok,
            "signinTries": signin_tries,
            "badArgsEmpty": bad_args.is_empty(),
            "noServerStarted": no_server_started,
            "gotLocalStats": got_local_stats,
            "gotRemoteStats": got_remote_stats,
            "remoteCleared": remote_cleared,
            "remoteDropped": remote_dropped,
            "damagedUntouched": damaged_untouched,
            "removedSkew": removed_skew,
            "tenHostsOk": ten_hosts_ok,
            "readyAndTargetsOk": ready_and_targets_ok,
            "titlesAndDisambiguationOk": titles_and_disambiguation_ok,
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
