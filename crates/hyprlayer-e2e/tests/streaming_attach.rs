// WHY: the log has no partial text, so a client attaching mid-block is given what the block already said.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::{Harness, LogCursor, SessionEvent, Stage};
use hyprlayer_e2e::codex_lead_stub;
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, eventually, json, text};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(800);

/// Streams two deltas, holds the block open until `<sandbox>/release` exists, then finishes it.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id|--resume) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
gate="$(dirname "$0")/../release"
delta() { printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"%s"}},"session_id":"%s","parent_tool_use_id":null}\n' "$1" "$sid"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$gate.$sid.stdin"
  case "$line" in
    *'"subtype":"initialize"'*) continue ;;
  esac
  printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"
  case "$line" in *E2E_LEFTOVER*) (sleep 60 &) ;; esac
  case "$line" in
    *E2E_LONG*)
      n=0
      while [ $n -lt 1200 ]; do
        n=$((n + 1))
        delta "word$n "
        sleep 0.03
      done
      ;;
    *E2E_FAST*)
      while :; do delta "fast "; sleep 0.001; done
      ;;
  esac
  delta "Rivers carve "
  delta "their patience "
  # Left in place: the title request runs this script too and waits on the same gate.
  while [ ! -f "$gate" ]; do sleep 0.05; done
  delta "into stone."
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Rivers carve their patience into stone."}]},"session_id":"%s"}\n' "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":1,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}\n' "$sid"
done
"#;

const PREFIX: &str = "Rivers carve their patience ";
const FULL: &str = "Rivers carve their patience into stone.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_attach() {
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", FAKE_CLAUDE);
    codex_lead_stub::stage(&sandbox, env!("CARGO_BIN_EXE_codex_lead"));
    let gate = sandbox.root.join("release");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("streaming_attach", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();

    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "Streaming attach").await;
    let ws = text(&view, "/item/id");

    j.step("a turn streams half a text block and holds it open");
    let (session, _prompt, _stream_id, mut first) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "E2E_STREAM".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$SESSION");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let mut first_seen = recv_until(&mut first, |seen| partial_text(seen) == PREFIX).await;
    j.guard(
        "the first client has the open block's prefix",
        partial_text(&first_seen) == PREFIX,
        json!({ "partial": partial_text(&first_seen) }),
    );

    j.step("a client resuming mid-block gets the prefix after the replay");
    let (_, _, _, mut late) = client
        .resume_session_stream(session.id.clone(), None, None, None, Some(LogCursor::Empty))
        .await
        .expect("resume_session");
    // The block is held open, so any partial text here can only be the seed.
    let late_before = recv_until(&mut late, |seen| partial_text(seen) == PREFIX).await;
    let replayed_user = late_before
        .iter()
        .position(|e| matches!(e, SessionEvent::UserMessage { .. }));
    let first_partial = late_before
        .iter()
        .position(|e| matches!(e, SessionEvent::PartialText { .. }));
    j.guard(
        "the streamed prefix arrives before any new delta",
        partial_text(&late_before) == PREFIX,
        json!({ "partial": partial_text(&late_before) }),
    );
    j.guard(
        "the prefix follows the replayed history",
        matches!((replayed_user, first_partial), (Some(u), Some(p)) if u < p),
        json!({ "events": shape(&late_before) }),
    );

    j.step("the block finishes on both streams");
    std::fs::write(&gate, "").expect("release the block");
    let late_rest = recv_until(&mut late, |seen| seen.iter().any(is_turn_done)).await;
    first_seen.extend(recv_until(&mut first, |seen| seen.iter().any(is_turn_done)).await);
    let late_all: Vec<_> = late_before.iter().chain(&late_rest).cloned().collect();
    j.guard(
        "the late client's deltas add up to the saved text, nothing doubled",
        partial_text(&late_all) == FULL,
        json!({ "partial": partial_text(&late_all) }),
    );
    j.guard(
        "the first client's deltas are untouched by the late attach",
        partial_text(&first_seen) == FULL,
        json!({ "partial": partial_text(&first_seen) }),
    );
    j.guard(
        "both clients receive the saved text",
        assistant_text(&late_all) == Some(FULL) && assistant_text(&first_seen) == Some(FULL),
        json!({ "late": shape(&late_all), "first": shape(&first_seen) }),
    );

    j.step("a client attaching after the block was saved gets no partial text");
    let (_, _, _, mut after) = client
        .resume_session_stream(session.id.clone(), None, None, None, Some(LogCursor::Empty))
        .await
        .expect("resume_session");
    let after_seen = quiet(&mut after).await;
    j.guard(
        "a saved block is not sent again as partial text",
        !after_seen
            .iter()
            .any(|e| matches!(e, SessionEvent::PartialText { .. })),
        json!({ "events": shape(&after_seen) }),
    );

    drop((first, late, after));

    j.step("a reply the server is killed in stays in the chat, up to its last save");
    let id = session.id.clone();
    let db = sandbox.app_data.join("hyprlayer.db");
    let stdin = sandbox.root.join(format!("release.{id}.stdin"));
    let (mut events, seen) = long_reply(&client, &id, "E2E_LONG until killed", 40).await;
    let commits = commits_in(&db);
    let more = recv_for(&mut events, Duration::from_secs(5)).await;
    let (tokens, commits) = (more.len(), commits_in(&db).saturating_sub(commits));
    let streamed = partial_text(&seen) + &partial_text(&more);
    j.note(
        "streamingFiveSeconds",
        json!({ "tokens": tokens, "databaseCommits": commits }),
    );
    j.guard(
        "streaming writes to the database every two seconds, not on every token",
        tokens > 40 && commits * 10 <= tokens,
        json!({ "atMostOneWriteForTenTokens": commits * 10 <= tokens, "manyTokens": tokens > 40 }),
    );
    drop(events);
    let crashed = server.crash().await;
    let (server, client) = boot(&mut j, &sandbox).await;
    let kept = replies_after(&client, &id, "E2E_LONG until killed").await;
    let first_kept = kept.first().cloned().unwrap_or_default();
    let lost = streamed.len().saturating_sub(first_kept.len());
    let per_second = partial_text(&more).len() / 5;
    j.guard(
        "the chat has one reply, the text the client saw but for its last seconds",
        crashed
            && kept.len() == 1
            && !first_kept.is_empty()
            && spoken().starts_with(&first_kept)
            && lost <= per_second * 4,
        json!({ "replies": kept.len(), "isWhatClaudeSaid": spoken().starts_with(&first_kept),
                "lostOnlyTheEnd": lost <= per_second * 4 }),
    );
    let told = eventually(IO, || wakes(&stdin).len() == 1).await;
    let wake = wakes(&stdin).pop().unwrap_or_default();
    let last_words = first_kept.trim_end().rsplit(' ').next().unwrap_or_default();
    j.guard(
        "the wake tells claude where the chat's copy ends, and that the rest is not in it",
        told && !last_words.is_empty()
            && wake.contains(&format!("{last_words}\\\"."))
            && wake.contains("it is not in the chat"),
        json!({ "woken": told, "namesTheEnd": wake.contains(&format!("{last_words}\\\".")) }),
    );
    j.guard(
        "nothing is kept beside the chat once it is in it",
        kept_pieces(&db, &id) == 0,
        json!({ "pieces": kept_pieces(&db, &id) }),
    );

    j.step("a reply a clean stop cuts off is kept whole");
    let (mut events, seen) = long_reply(&client, &id, "E2E_LONG until stopped", 40).await;
    let (stopped, rest) = tokio::join!(server.shutdown(&client), recv_for(&mut events, IO));
    let streamed = partial_text(&seen) + &partial_text(&rest);
    drop(events);
    let (server, client) = boot(&mut j, &sandbox).await;
    let kept = replies_after(&client, &id, "E2E_LONG until stopped").await;
    let first_kept = kept.first().cloned().unwrap_or_default();
    j.guard(
        "the chat has one reply, with all the client saw",
        stopped.status.success()
            && kept.len() == 1
            && !streamed.is_empty()
            && first_kept.starts_with(&streamed)
            && spoken().starts_with(&first_kept),
        json!({ "replies": kept.len(), "hasAllTheClientSaw": first_kept.starts_with(&streamed) }),
    );
    eventually(IO, || wakes(&stdin).len() == 2).await;

    j.step("a session killed or rewound as it writes leaves no pieces behind");
    let mut left = Vec::new();
    for (how, says) in [("killed", "E2E_LONG E2E_LEFTOVER"), ("rewound", "E2E_FAST")] {
        let asked = format!("{says} until {how}");
        let (events, seen) = long_reply(&client, &id, &asked, 40).await;
        let saved = eventually(IO, || kept_pieces(&db, &id) > 0).await;
        drop(events);
        match how {
            "killed" => client.kill_session(id.clone()).await.expect("kill_session"),
            _ => {
                let log = client.get_session_log(id.clone()).await.expect("the log");
                let turns = log
                    .iter()
                    .filter(|row| matches!(row.event, SessionEvent::UserMessage { .. }))
                    .count();
                drop(
                    client
                        .rewind_session_stream(id.clone(), turns as u32, None)
                        .await
                        .expect("rewind_session"),
                );
            }
        }
        let gone = eventually(IO, || kept_pieces(&db, &id) == 0).await;
        let log = client.get_session_log(id.clone()).await.expect("the log");
        let ends_with: Vec<&str> = (log.iter().rev())
            .take_while(|row| !matches!(row.event, SessionEvent::UserMessage { .. }))
            .map(|row| row.event.kind())
            .filter(|kind| ["assistantText", "rewound"].contains(kind))
            .collect();
        left.push(
            json!({ "how": how, "streamed": !seen.is_empty(), "savedWhileWriting": saved,
                          "noPiecesAfter": gone, "endsWith": ends_with }),
        );
    }
    j.guard(
        "each takes its saved pieces with it, and only the killed one keeps the reply",
        left.iter()
            .map(|run| run["endsWith"].clone())
            .collect::<Vec<_>>()
            == [
                json!(["assistantText"]),
                json!(["rewound", "assistantText"]),
            ]
            && (left.iter())
                .all(|run| run["savedWhileWriting"] == true && run["noPiecesAfter"] == true),
        json!({ "runs": left }),
    );

    j.step("a rewind codex carries out drops the rest of the turn it removed, and no later turn's words");
    let id = codex_chat(&mut j, &client, &ws).await;
    let mut heard = Vec::new();
    for (then, relaunched) in [
        ("a turn starts after", true),
        ("a silent turn goes on", false),
        ("refused in a silent turn", false),
    ] {
        ask(&client, &id, "Answer this.", is_turn_done).await;
        if relaunched {
            client.kill_session(id.clone()).await.expect("kill_session");
            exited(&client, &id).await;
            resume(&client, &id).await;
        }
        codex_lead_stub::write_control(&sandbox, "rewind", then);
        heard.push((then, rewind(&client, &id, 2).await));
        codex_lead_stub::clear_control(&sandbox, "rewind");
    }
    ask(&client, &id, "E2E_WRITES", |e| {
        matches!(e, SessionEvent::PartialText { .. })
    })
    .await;
    client
        .rewind_session_stream(id.clone(), 2, None)
        .await
        .expect("rewind_session");
    codex_lead_stub::write_control(&sandbox, "rewind", "the turn goes on");
    heard.push(("the turn goes on", rewind(&client, &id, 1).await));
    j.guard(
        "the chat has the later turn's words and none of a removed turn's",
        heard
            == [
                (
                    "a turn starts after",
                    (true, strings(&["Later words.", "turnDone"])),
                ),
                ("a silent turn goes on", (true, strings(&["turnDone"]))),
                ("refused in a silent turn", (false, strings(&[]))),
                ("the turn goes on", (true, strings(&["turnDone"]))),
            ],
        json!({ "rewinds": heard }),
    );

    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success(),
        json!({ "exit": stopped.status.code() }),
    );

    j.finish();
}

async fn boot(j: &mut Journey, sandbox: &Sandbox) -> (Server, Arc<RpcClient>) {
    let server = Server::start(sandbox).await;
    let client = server.client();
    j.call(
        &client,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("LANG".to_string(), "C.UTF-8".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    (server, client)
}

async fn codex_chat(j: &mut Journey, client: &RpcClient, ws: &str) -> String {
    let (session, _, _, mut events) = client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "Say hello.".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    j.alias(&session.id, "$CODEX");
    j.call(
        client,
        Request::LaunchAndConverse {
            session_id: session.id.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    recv_until(&mut events, |seen| seen.iter().any(is_turn_done)).await;
    session.id
}

async fn resume(client: &RpcClient, id: &str) -> EventStream<SessionEvent> {
    client
        .resume_session_stream(id.to_string(), None, None, None, None)
        .await
        .expect("resume_session")
        .3
}

fn strings(of: &[&str]) -> Vec<String> {
    of.iter().map(|s| s.to_string()).collect()
}

async fn exited(client: &RpcClient, id: &str) {
    let deadline = tokio::time::Instant::now() + IO;
    while tokio::time::Instant::now() < deadline
        && (client.list_active_sessions().await)
            .is_ok_and(|live| live.iter().any(|active| active.session.id == id))
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn ask(client: &RpcClient, id: &str, text: &str, until: fn(&SessionEvent) -> bool) {
    let mut events = resume(client, id).await;
    client
        .send_user_message(id.to_string(), text.into(), vec![], None, None, None)
        .await
        .expect("send_user_message");
    recv_until(&mut events, |seen| seen.iter().any(until)).await;
}

async fn rewind(client: &RpcClient, id: &str, user_turn: u32) -> (bool, Vec<String>) {
    let (_, live, _, mut events) = client
        .rewind_session_stream(id.to_string(), user_turn, None)
        .await
        .expect("rewind_session");
    if live {
        recv_until(&mut events, |seen| seen.iter().any(is_turn_done)).await;
    }
    let log = (client.get_session_log(id.to_string()).await).expect("the log");
    let rewound = (log.iter()).rposition(|row| matches!(row.event, SessionEvent::Rewound { .. }));
    let logged: Vec<String> = log[rewound.map_or(0, |at| at + 1)..]
        .iter()
        .filter_map(|row| match &row.event {
            SessionEvent::AssistantText { text, .. } => Some(text.chars().take(24).collect()),
            SessionEvent::TurnDone { .. } => Some(row.event.kind().to_string()),
            _ => None,
        })
        .collect();
    (live, logged)
}

async fn long_reply(
    client: &RpcClient,
    id: &str,
    text: &str,
    tokens: usize,
) -> (EventStream<SessionEvent>, Vec<SessionEvent>) {
    let mut events = resume(client, id).await;
    client
        .send_user_message(id.to_string(), text.into(), vec![], None, None, None)
        .await
        .expect("send_user_message");
    let partials = |seen: &[SessionEvent]| partial_text(seen).split_whitespace().count();
    let seen = recv_until(&mut events, |seen| partials(seen) >= tokens).await;
    (events, seen)
}

fn spoken() -> String {
    (1..=1200).map(|n| format!("word{n} ")).collect()
}

async fn recv_for(events: &mut EventStream<SessionEvent>, window: Duration) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    let _ = tokio::time::timeout(window, async {
        while let Some(event) = events.recv().await {
            seen.push(event);
        }
    })
    .await;
    seen
}

async fn replies_after(client: &RpcClient, id: &str, asked: &str) -> Vec<String> {
    client
        .get_session_log(id.to_string())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|row| row.event)
        .skip_while(|e| !matches!(e, SessionEvent::UserMessage { text, .. } if text == asked))
        .skip(1)
        .take_while(|e| !matches!(e, SessionEvent::UserMessage { .. }))
        .filter_map(|e| match e {
            SessionEvent::AssistantText { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

fn wakes(stdin: &Path) -> Vec<String> {
    std::fs::read_to_string(stdin)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("[from hyprlayer]"))
        .map(str::to_string)
        .collect()
}

fn kept_pieces(db: &Path, id: &str) -> i64 {
    rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM partial_replies WHERE session_id = ?1",
                [id],
                |row| row.get(0),
            )
        })
        .unwrap_or(-1)
}

// WHY: a WAL frame that ends a commit carries the database's size, and the others carry zero.
fn commits_in(db: &Path) -> usize {
    let wal = std::fs::read(db.with_extension("db-wal")).unwrap_or_default();
    let word = |bytes: &[u8]| u32::from_be_bytes(bytes.try_into().expect("four bytes"));
    let Some(header) = wal.get(..32) else {
        return 0;
    };
    wal[32..]
        .chunks(24 + word(&header[8..12]) as usize)
        .filter(|frame| frame.len() > 24 && frame[8..16] == header[16..24])
        .filter(|frame| word(&frame[4..8]) != 0)
        .count()
}

fn partial_text(events: &[SessionEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::PartialText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn assistant_text(events: &[SessionEvent]) -> Option<&str> {
    events.iter().find_map(|e| match e {
        SessionEvent::AssistantText { text, .. } => Some(text.as_str()),
        _ => None,
    })
}

fn is_turn_done(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::TurnDone { .. })
}

fn shape(events: &[SessionEvent]) -> Vec<String> {
    events
        .iter()
        .map(|e| match e {
            SessionEvent::PartialText { text, .. } => format!("partialText:{text}"),
            SessionEvent::AssistantText { text, .. } => format!("assistantText:{text}"),
            other => other.kind().to_string(),
        })
        .collect()
}

async fn recv_until(
    events: &mut EventStream<SessionEvent>,
    stop: impl Fn(&[SessionEvent]) -> bool,
) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            seen.push(event);
            if stop(&seen) {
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
