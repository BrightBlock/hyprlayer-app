#![cfg(unix)] // windows: a harness is in a kill-on-close job, so none outlives its server or ignores its end

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyprlayer_core::{Harness, SessionEvent, Stage};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(3);
const PAST_THE_RESERVATIONS: Duration = Duration::from_secs(33);
const MANY: usize = 34;
const CARRY_ON: &str = "carry on";
const STOPPED_WORK: &str = "do not start or go on with the stopped work";

// WHY: measured on claude 2.1.358: it refuses `--session-id` for an id with a transcript, refuses to
// `--resume` one with no whole message, and keeps each message it reads under the uuid it came with.
// It gives a queued message back when asked, and refuses to rewind while it holds one.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
sid=""
stubborn=""
how="new"
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    --resume) sid="$2"; how="resume"; shift 2 ;;
    *) shift ;;
  esac
done
[ -n "$sid" ] || exit 0
stub="$(dirname "$0")/../stub"
projects="$HOME/.claude/projects/stub"
mkdir -p "$stub" "$projects"
transcript="$projects/$sid.jsonl"
last="$(cat "$stub/$sid.pid" 2>/dev/null)"
beside="alone"
[ -n "$last" ] && kill -0 "$last" 2>/dev/null && beside="beside"
printf '%s\n' "$$" > "$stub/$sid.pid"
printf '%s %s\n' "$how" "$beside" >> "$stub/$sid.launches"
if [ "$how" = "new" ] && [ -e "$transcript" ]; then
  echo "Error: Session ID $sid is already in use." >&2
  exit 1
fi
if [ "$how" = "resume" ] && ! grep -q '^{.*"type":"user".*}$' "$transcript" 2>/dev/null; then
  echo "No conversation found with session ID: $sid" >&2
  exit 1
fi
linger() { while :; do sleep 1; done; }
lifecycle() { printf '{"type":"command_lifecycle","command_uuid":"%s","state":"%s","session_id":"%s"}\n' "$uuid" "$1" "$sid"; }
init() { printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-e2e","tools":[]}\n' "$sid"; }
result() { printf '{"type":"result","subtype":"%s","is_error":%s,"terminal_reason":"%s","session_id":"%s","num_turns":1,"total_cost_usd":0,"usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}\n' "$1" "$2" "$3" "$sid"; }
answer() {
  request="$(printf '%s' "$1" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')"
  printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":%s}}\n' "$request" "$2"
}
work() {
  waits=""
  while IFS= read -r next; do
    case "$next" in
      *'"type":"user"'*) waits="$(printf '%s' "$next" | sed 's/.*"uuid":"\([^"]*\)".*/\1/')" ;;
      *'"subtype":"cancel_async_message"'*)
        answer "$next" '{"cancelled":true}'
        printf '{"type":"command_lifecycle","command_uuid":"%s","state":"cancelled","session_id":"%s"}\n' "$waits" "$sid"
        waits=""
        ;;
      *'"subtype":"rewind_conversation"'*)
        if [ -n "$waits" ]; then
          answer "$next" '{"rewound":false,"error":"commands queued"}'
          continue
        fi
        sed '$d' "$stub/$sid.memory" > "$stub/$sid.kept" && mv "$stub/$sid.kept" "$stub/$sid.memory"
        tip="$before"
        answer "$next" '{"rewound":true}'
        return
        ;;
      *'"subtype":"interrupt"'*) return ;;
    esac
  done
}
tip=""
if [ "$how" = "resume" ]; then
  cp "$transcript" "$stub/$sid.memory"
  tip="$(sed -n '$s/.*"uuid":"\([^"]*\)".*/\1/p' "$transcript")"
fi
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) printf 'hook\n' >> "$stub/$sid.hooks"; continue ;;
    *'"type":"user"'*) ;;
    *) continue ;;
  esac
  uuid="$(printf '%s' "$line" | sed 's/.*"uuid":"\([^"]*\)".*/\1/')"
  case "$line" in
    *DIES_BOOTING*)
      printf '{"type":"mode","mode":"normal"}\n' > "$transcript"
      trap '' TERM
      linger
      ;;
  esac
  printf '%s\n' "$line" >> "$stub/$sid.reads"
  printf '{"parentUuid":"%s",%s\n' "$tip" "${line#?}" >> "$transcript"
  before="$tip"
  tip="$uuid"
  printf '%s\n' "$line" >> "$stub/$sid.memory"
  case "$line" in
    *DIES_WORKING*) trap '' TERM; linger ;;
    *READ_UNSAID*) linger ;;
  esac
  lifecycle started
  init
  case "$line" in
    *OUTLIVES*)
      trap '' TERM PIPE
      while [ ! -e "$stub/crashed" ]; do sleep 0.1; done
      continue
      ;;
    *HOLDS_THE_TURN*)
      while [ ! -e "$stub/go" ]; do sleep 0.1; done
      result success false completed
      ;;
    *WORKS_ON*)
      work
      result error_during_execution true aborted_streaming
      ;;
    *CUT_SHORT*)
      while IFS= read -r stop; do
        case "$stop" in *'"subtype":"interrupt"'*) break ;; esac
      done
      result error_during_execution true aborted_streaming
      ;;
    *) result success false completed ;;
  esac
  lifecycle completed
  case "$line" in
    *GO_DEAF*) linger ;;
    *IGNORE_TERM*) trap '' TERM; stubborn=1 ;;
    *'"content":"/context'*)
      printf '{"type":"user","isReplay":true,"uuid":"peer-1","origin":{"kind":"peer","name":"another session","from":"peer","body":"Start on the parser."},"message":{"role":"user","content":[{"type":"text","text":"Start on the parser."}]},"session_id":"%s"}\n' "$sid"
      init
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Reading the parser."}]},"session_id":"%s"}\n' "$sid"
      ;;
  esac
done
[ -z "$stubborn" ] || linger
"#;

struct Stub {
    dir: PathBuf,
    transcripts: PathBuf,
}

impl Stub {
    fn new(sandbox: &Sandbox) -> Self {
        sandbox.stage_tool("claude", FAKE_CLAUDE);
        Self {
            dir: sandbox.root.join("stub"),
            transcripts: sandbox.home.join(".claude/projects/stub"),
        }
    }

    fn lines(&self, id: &str, kind: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(format!("{id}.{kind}")))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn reads_of(&self, id: &str, said: &str) -> usize {
        let reads = self.lines(id, "reads");
        reads.iter().filter(|line| line.contains(said)).count()
    }

    fn pid(&self, id: &str) -> u32 {
        self.lines(id, "pid")
            .first()
            .and_then(|pid| pid.parse().ok())
            .expect("the stub's pid")
    }

    fn set_aside(&self, id: &str) -> usize {
        std::fs::read_dir(&self.transcripts)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with(id) && !name.ends_with(".jsonl")
            })
            .count()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_keeps_messages() {
    let sandbox = Sandbox::new();
    let stub = Stub::new(&sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("crash_keeps_messages", &sandbox);
    let (server, client) = boot(&mut j, &sandbox).await;
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let ws = text(
        &create_workstream(&mut j, &client, &project, "Crashes").await,
        "/item/id",
    );

    let (busy, events) = start(&mut j, &client, &ws, "HOLDS_THE_TURN").await;
    j.alias(&busy, "$BUSY");
    eventually(IO, || stub.reads_of(&busy, "HOLDS_THE_TURN") == 1).await;
    drop(until(events, |e| matches!(e, SessionEvent::Init { .. })).await);
    let ids: Vec<String> = std::iter::repeat_with(|| uuid::Uuid::new_v4().to_string())
        .take(MANY)
        .collect();
    for (n, id) in ids.iter().enumerate() {
        send_as(&client, &busy, &format!("NOTE_{n:02}"), id)
            .await
            .expect("send a note");
    }
    let all_sent = Instant::now();

    j.step("a person restarts a harness that ignores its first signal");
    let (slow, events) = start(&mut j, &client, &ws, "IGNORE_TERM first").await;
    j.alias(&slow, "$SLOW");
    done(events).await;
    let old = stub.pid(&slow);
    let restarted = client
        .restart_session_stream(slow.clone(), None, None, None)
        .await;
    send(&client, &slow, "after the restart").await.ok();
    eventually(IO, || stub.reads_of(&slow, "after the restart") == 1).await;
    std::process::Command::new("kill")
        .args(["-9", &format!("-{old}")])
        .status()
        .expect("end the old harness");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let sent = send(&client, &slow, "once the old one is gone").await;
    let read = eventually(IO, || stub.reads_of(&slow, "once the old one is gone") == 1).await;
    let launches = stub.lines(&slow, "launches");
    j.guard(
        "the new harness starts only once the old one is gone",
        launches == ["new alone", "resume alone"],
        json!({ "launches": launches }),
    );
    j.guard(
        "the restarted session takes messages, before and after the old one's exit lands",
        restarted.is_ok() && sent.is_ok() && read,
        json!({ "restarted": restarted.is_ok(), "sent": sent.err().map(|e| e.code), "read": read }),
    );
    drop(restarted);

    j.step(
        "a desktop asks again about every message that has waited longer than the server tracks",
    );
    tokio::time::sleep(PAST_THE_RESERVATIONS.saturating_sub(all_sent.elapsed())).await;
    let mut asked = 0;
    for (n, id) in ids.iter().enumerate() {
        asked += usize::from(
            send_as(&client, &busy, &format!("NOTE_{n:02}"), id)
                .await
                .is_ok(),
        );
    }
    std::fs::write(stub.dir.join("go"), "").expect("end the held turn");
    let last = format!("NOTE_{:02}", MANY - 1);
    eventually(IO, || stub.reads_of(&busy, &last) == 1).await;
    tokio::time::sleep(QUIET).await;
    let twice: Vec<String> = (0..MANY)
        .map(|n| format!("NOTE_{n:02}"))
        .filter(|note| stub.reads_of(&busy, note) != 1)
        .collect();
    let shown = user_rows(&mut j, &client, &busy, "NOTE_").await;
    j.guard(
        "claude reads each of them once, and the chat shows each once",
        asked == MANY && twice.is_empty() && shown == MANY,
        json!({ "asked": asked, "notReadOnce": twice, "shown": shown }),
    );

    j.step("a rewind while a message waits");
    let (rewound, events) = start(&mut j, &client, &ws, "hello").await;
    j.alias(&rewound, "$REWOUND");
    done(events).await;
    send(&client, &rewound, "WORKS_ON a mistake")
        .await
        .expect("send");
    eventually(IO, || stub.reads_of(&rewound, "WORKS_ON") == 1).await;
    let waited = uuid::Uuid::new_v4().to_string();
    send_as(&client, &rewound, "THE_FOLLOW_UP", &waited)
        .await
        .expect("send");
    let refused = client
        .rewind_session_stream(rewound.clone(), 1, None)
        .await
        .err();
    let kept = user_rows(&mut j, &client, &rewound, "WORKS_ON").await;
    let given_back = declined(&mut j, &client, &rewound, &waited).await;
    j.guard(
        "one claude refuses says so, cuts nothing and gives the message back",
        refused.as_ref().is_some_and(|e| e.code == "rewind_refused")
            && kept == 1
            && given_back
            && stub.lines(&rewound, "launches") == ["new alone"],
        json!({
            "refused": refused.map(|e| json!({ "code": e.code, "message": e.message, "remedy": e.remedy })),
            "shown": kept,
            "givenBack": given_back,
        }),
    );
    let declined_first = waited;
    let waited = uuid::Uuid::new_v4().to_string();
    send_as(&client, &rewound, "THE_FOLLOW_UP", &waited)
        .await
        .expect("send");
    let live = client
        .rewind_session_stream(rewound.clone(), 2, None)
        .await
        .map(|(_, live, ..)| live);
    let given_back = declined(&mut j, &client, &rewound, &waited).await;
    let asked = send_as(&client, &rewound, "THE_FOLLOW_UP", &waited).await;
    let asked_first = send_as(&client, &rewound, "THE_FOLLOW_UP", &declined_first).await;
    let sent = send(&client, &rewound, "THE_FOLLOW_UP").await;
    eventually(IO, || stub.reads_of(&rewound, "THE_FOLLOW_UP") == 1).await;
    tokio::time::sleep(QUIET).await;
    let remembered = stub.lines(&rewound, "memory");
    let mistake = remembered.iter().any(|line| line.contains("WORKS_ON"));
    let rows = user_rows(&mut j, &client, &rewound, "THE_FOLLOW_UP").await;
    let still_shown = user_rows(&mut j, &client, &rewound, "WORKS_ON").await;
    j.guard(
        "one it takes leaves claude without the removed turn, and the message goes in once after it",
        matches!(live, Ok(true))
            && given_back
            && asked.is_ok()
            && asked_first.is_ok()
            && sent.is_ok()
            && !mistake
            && remembered.len() == 2
            && stub.reads_of(&rewound, "THE_FOLLOW_UP") == 1
            && rows == 1
            && still_shown == 0,
        json!({
            "rewound": live.map_err(|e| e.code),
            "givenBack": given_back,
            "remembers": remembered.len(),
            "remembersTheMistake": mistake,
            "read": stub.reads_of(&rewound, "THE_FOLLOW_UP"),
            "shown": rows,
        }),
    );

    j.step("the server crashes while another session's message, sent after a Stop, is worked on");
    let (told, events) = start(&mut j, &client, &ws, "CUT_SHORT the build").await;
    j.alias(&told, "$TOLD");
    eventually(IO, || stub.reads_of(&told, "CUT_SHORT") == 1).await;
    let mut events = until(events, |e| matches!(e, SessionEvent::Init { .. })).await;
    client
        .interrupt_session(told.clone())
        .await
        .expect("interrupt_session");
    events = until(events, |e| matches!(e, SessionEvent::TurnDone { .. })).await;
    send(&client, &told, "/context")
        .await
        .expect("send /context");
    until(events, |e| matches!(e, SessionEvent::AssistantText { .. })).await;

    let (working, events) = start(&mut j, &client, &ws, "DIES_WORKING on the parser").await;
    j.alias(&working, "$WORKING");
    eventually(IO, || stub.reads_of(&working, "DIES_WORKING") == 1).await;
    drop(events);
    let (booting, events) = start(&mut j, &client, &ws, "DIES_BOOTING first").await;
    j.alias(&booting, "$BOOTING");
    eventually(IO, || {
        stub.transcripts.join(format!("{booting}.jsonl")).exists()
    })
    .await;
    drop(events);
    let (unsaid, events) = start(&mut j, &client, &ws, "hello").await;
    j.alias(&unsaid, "$UNSAID");
    done(events).await;
    send(&client, &unsaid, "READ_UNSAID by a leftover")
        .await
        .expect("send");
    eventually(IO, || stub.reads_of(&unsaid, "READ_UNSAID") == 1).await;

    let (joined, events) = start(&mut j, &client, &ws, "hello").await;
    j.alias(&joined, "$JOINED");
    done(events).await;
    send(&client, &joined, "OUTLIVES the server")
        .await
        .expect("send");
    eventually(IO, || stub.reads_of(&joined, "OUTLIVES") == 1).await;
    let waiting = uuid::Uuid::new_v4().to_string();
    send_as(&client, &joined, "READ_UNSAID mid-turn", &waiting)
        .await
        .expect("send");

    let (regretted, events) = start(&mut j, &client, &ws, "hello").await;
    j.alias(&regretted, "$REGRETTED");
    done(events).await;
    send(&client, &regretted, "WORKS_ON the build")
        .await
        .expect("send");
    eventually(IO, || stub.reads_of(&regretted, "WORKS_ON") == 1).await;
    let withdrawn = uuid::Uuid::new_v4().to_string();
    send_as(&client, &regretted, "TAKEN_BACK by its writer", &withdrawn)
        .await
        .expect("send");
    let taken = client
        .cancel_queued_message(regretted.clone(), withdrawn.clone())
        .await;

    // WHY: a leftover outlives its server, so a test killed before the next one starts must end it itself.
    for id in [&told, &working, &booting, &unsaid, &joined, &regretted] {
        sandbox.ends_with_test(stub.pid(id));
    }
    let crashed = server.crash().await;
    std::fs::write(stub.dir.join("crashed"), "").expect("tell the leftovers");
    eventually(IO, || stub.reads_of(&joined, "READ_UNSAID") == 1).await;
    let (server, client) = boot(&mut j, &sandbox).await;
    let woken = eventually(IO, || stub.reads_of(&told, "[from hyprlayer]") == 1).await;
    let reads = stub.lines(&told, "reads");
    let wake = reads.last().cloned().unwrap_or_default();
    j.guard(
        "the restart tells it to carry on, not that its stop still stands",
        crashed
            && woken
            && wake.contains(CARRY_ON)
            && !wake.contains(STOPPED_WORK)
            && stub.lines(&told, "hooks").is_empty(),
        json!({
            "woken": woken,
            "carryOn": wake.contains(CARRY_ON),
            "stopStands": wake.contains(STOPPED_WORK),
            "hooks": stub.lines(&told, "hooks").len(),
        }),
    );

    j.step("a message the leftover claude read before the crash is not given again");
    eventually(IO, || stub.reads_of(&unsaid, "[from hyprlayer]") == 1).await;
    tokio::time::sleep(QUIET).await;
    let rows = user_rows(&mut j, &client, &unsaid, "READ_UNSAID").await;
    j.guard(
        "it is read once and shown once, and claude is told to carry on",
        stub.reads_of(&unsaid, "READ_UNSAID") == 1
            && stub.reads_of(&unsaid, "[from hyprlayer]") == 1
            && rows == 1,
        json!({
            "read": stub.reads_of(&unsaid, "READ_UNSAID"),
            "wakes": stub.reads_of(&unsaid, "[from hyprlayer]"),
            "shown": rows,
        }),
    );

    eventually(IO, || stub.reads_of(&joined, "[from hyprlayer]") == 1).await;
    let asked = send_as(&client, &joined, "READ_UNSAID mid-turn", &waiting).await;
    tokio::time::sleep(QUIET).await;
    let rows = user_rows(&mut j, &client, &joined, "READ_UNSAID").await;
    j.guard(
        "nor one it read that the chat had not shown yet, when the desktop asks about it",
        asked.is_ok() && stub.reads_of(&joined, "READ_UNSAID") == 1 && rows == 1,
        json!({
            "asked": asked.is_ok(),
            "read": stub.reads_of(&joined, "READ_UNSAID"),
            "shown": rows,
        }),
    );

    j.step("a message its writer took back before the crash stays taken back");
    eventually(IO, || stub.reads_of(&regretted, "[from hyprlayer]") == 1).await;
    let asked = send_as(&client, &regretted, "TAKEN_BACK by its writer", &withdrawn).await;
    tokio::time::sleep(QUIET).await;
    let given = stub.reads_of(&regretted, "TAKEN_BACK");
    let rows = user_rows(&mut j, &client, &regretted, "TAKEN_BACK").await;
    j.guard(
        "claude is not given it, even when a desktop that missed the answer asks about it",
        matches!(taken, Ok(true)) && asked.is_ok() && given == 0 && rows == 0,
        json!({ "taken": taken.ok(), "asked": asked.is_ok(), "read": given, "shown": rows }),
    );

    j.step("Retry after a crash during the first message");
    let retried = retry(&client, &working).await;
    let reads = stub.lines(&working, "reads");
    let last = reads.last().cloned().unwrap_or_default();
    let launches = stub.lines(&working, "launches");
    j.guard(
        "it goes on with the leftover's conversation, once the leftover is gone",
        retried
            && launches == ["new alone", "resume alone"]
            && reads.len() == 2
            && last.contains("[from hyprlayer]")
            && last.contains(CARRY_ON),
        json!({
            "retried": retried,
            "launches": launches,
            "reads": reads.len(),
            "carryOn": last.contains(CARRY_ON),
        }),
    );
    let names = prompt_names(&mut j, &client, &working).await;
    j.guard(
        "the chat shows the line as hyprlayer's, not the user's",
        names == [Value::Null, json!("hyprlayer:restart")],
        json!({ "promptNames": names }),
    );
    let retried = retry(&client, &booting).await;
    let launches = stub.lines(&booting, "launches");
    j.guard(
        "with no message in that conversation, it starts fresh with the prompt and keeps the file",
        launches == ["new alone", "new alone"] && stub.set_aside(&booting) == 1,
        json!({ "retried": retried, "launches": launches, "setAside": stub.set_aside(&booting) }),
    );

    j.step("the server stops right after a message is sent, before claude reads it");
    let mut sent = Vec::new();
    for (name, said) in [
        ("$KEPT", "UNREAD keep me"),
        ("$STOPPED", "UNREAD then stopped"),
        ("$KILLED", "UNREAD then killed"),
    ] {
        let (id, events) = start(&mut j, &client, &ws, "GO_DEAF").await;
        j.alias(&id, name);
        done(events).await;
        send(&client, &id, said).await.expect("send");
        while user_rows(&mut j, &client, &id, said).await == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        sent.push(id);
    }
    let [kept, stopped, killed] = sent.as_slice() else {
        unreachable!("three sessions")
    };
    client
        .interrupt_session(stopped.clone())
        .await
        .expect("interrupt_session");
    j.call(
        &client,
        Request::KillSession {
            session_id: killed.clone(),
        },
    )
    .await
    .expect("kill_session");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let down = server.shutdown(&client).await;
    let (server, client) = boot(&mut j, &sandbox).await;
    let read = eventually(IO, || stub.reads_of(kept, "UNREAD") == 1).await;
    for id in [stopped, killed] {
        client
            .resume_session_stream(id.clone(), None, None, None, None)
            .await
            .expect("resume_session");
        send(&client, id, "what I write next").await.expect("send");
        eventually(IO, || stub.reads_of(id, "what I write next") == 1).await;
    }
    tokio::time::sleep(QUIET).await;
    let shown = user_rows(&mut j, &client, kept, "UNREAD").await;
    j.guard(
        "claude reads it once after the restart, and the chat shows it once",
        down.status.success() && read && stub.reads_of(kept, "UNREAD") == 1 && shown == 1,
        json!({ "read": stub.reads_of(kept, "UNREAD"), "shown": shown }),
    );
    j.guard(
        "one a Stop or a kill followed is not given again",
        stub.reads_of(stopped, "UNREAD") == 0 && stub.reads_of(killed, "UNREAD") == 0,
        json!({
            "stopped": stub.reads_of(stopped, "UNREAD"),
            "killed": stub.reads_of(killed, "UNREAD"),
        }),
    );

    j.step("the server crashes right after a Stop or a Force Stop");
    let mut cut = Vec::new();
    for n in 0..4 {
        let (id, events) = start(&mut j, &client, &ws, "GO_DEAF").await;
        j.alias(&id, format!("$CUT{n}"));
        done(events).await;
        send(&client, &id, "UNREAD then stopped")
            .await
            .expect("send");
        while user_rows(&mut j, &client, &id, "UNREAD").await == 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        cut.push(id);
    }
    cut.iter()
        .for_each(|id| sandbox.ends_with_test(stub.pid(id)));
    let stop = async |n: usize| match n % 2 {
        0 => client.interrupt_session(cut[n].clone()).await,
        _ => client.kill_session(cut[n].clone()).await,
    };
    let stopped = <[_; 4]>::from(tokio::join!(stop(0), stop(1), stop(2), stop(3)));
    let crashed = server.crash().await;
    let (server, client) = boot(&mut j, &sandbox).await;
    for id in &cut {
        client
            .resume_session_stream(id.clone(), None, None, None, None)
            .await
            .expect("resume_session");
        send(&client, id, "what I write next").await.expect("send");
        eventually(IO, || stub.reads_of(id, "what I write next") == 1).await;
    }
    tokio::time::sleep(QUIET).await;
    let again: usize = cut.iter().map(|id| stub.reads_of(id, "UNREAD")).sum();
    j.guard(
        "no message a Stop cut comes back",
        crashed && stopped.iter().all(Result::is_ok) && again == 0,
        json!({ "sessions": cut.len(), "givenAgain": again }),
    );

    server.shutdown(&client).await;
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
    j.call(
        &client,
        Request::AnnounceClient {
            client_id: "e2e-desk".into(),
            device: "desk".into(),
            capabilities: Vec::new(),
        },
    )
    .await
    .expect("announce_client");
    (server, client)
}

async fn start(
    j: &mut Journey,
    client: &RpcClient,
    ws: &str,
    said: &str,
) -> (String, EventStream<SessionEvent>) {
    let (session, _, _, events) = client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            said.into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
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
    (session.id, events)
}

async fn send(client: &RpcClient, id: &str, said: &str) -> Result<(), hyprlayer_proto::WireError> {
    send_as(client, id, said, &uuid::Uuid::new_v4().to_string()).await
}

async fn send_as(
    client: &RpcClient,
    id: &str,
    said: &str,
    message: &str,
) -> Result<(), hyprlayer_proto::WireError> {
    client
        .send_user_message(
            id.to_string(),
            said.to_string(),
            Vec::new(),
            None,
            Some(message.to_string()),
            None,
        )
        .await
}

async fn retry(client: &RpcClient, id: &str) -> bool {
    match client
        .restart_session_stream(id.to_string(), None, None, None)
        .await
    {
        Ok((_, _, _, events)) => done(events).await,
        Err(_) => false,
    }
}

async fn done(events: EventStream<SessionEvent>) -> bool {
    let mut events = events;
    let turn = async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return true;
            }
        }
        false
    };
    tokio::time::timeout(IO, turn).await.unwrap_or(false)
}

async fn until(
    mut events: EventStream<SessionEvent>,
    stop: impl Fn(&SessionEvent) -> bool,
) -> EventStream<SessionEvent> {
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if stop(&event) {
                return;
            }
        }
    })
    .await;
    events
}

async fn log(j: &mut Journey, client: &RpcClient, id: &str) -> Vec<Value> {
    j.call(
        client,
        Request::GetSessionLog {
            session_id: id.to_string(),
        },
    )
    .await
    .expect("get_session_log")
    .as_array()
    .cloned()
    .unwrap_or_default()
}

async fn user_rows(j: &mut Journey, client: &RpcClient, id: &str, said: &str) -> usize {
    log(j, client, id)
        .await
        .iter()
        .filter(|row| {
            text(row, "/event/kind") == "userMessage" && text(row, "/event/text").contains(said)
        })
        .count()
}

async fn declined(j: &mut Journey, client: &RpcClient, id: &str, message: &str) -> bool {
    log(j, client, id).await.iter().any(|row| {
        text(row, "/event/commandUuid") == message && text(row, "/event/state") == "cancelled"
    })
}

async fn prompt_names(j: &mut Journey, client: &RpcClient, id: &str) -> Vec<Value> {
    log(j, client, id)
        .await
        .iter()
        .filter(|row| text(row, "/event/kind") == "userMessage")
        .map(|row| {
            row.pointer("/event/promptName")
                .cloned()
                .unwrap_or(Value::Null)
        })
        .collect()
}
