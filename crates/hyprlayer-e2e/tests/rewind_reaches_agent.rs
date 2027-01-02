use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::{Harness, PermissionMode, SessionEvent, Stage};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, agy_stub, eventually, json, text};
use hyprlayer_server::client::{EventStream, RpcClient};
use hyprlayer_server::streams::{StreamRequest, StreamResponse, StreamStartOpts};

const IO: Duration = Duration::from_secs(30);
const WORDS: [&str; 8] = [
    "ALPHA", "BRAVO", "CHARLIE", "DELTA", "ECHO", "FOXTROT", "GOLF", "HOTEL",
];
const HARNESSES: [Harness; 4] = [
    Harness::Claude,
    Harness::Codex,
    Harness::Opencode,
    Harness::Antigravity,
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewind_reaches_agent() {
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_CLAUDE_RESUME_WAIT_MS", "5000");
    sandbox.stage_binary("claude", Path::new(env!("CARGO_BIN_EXE_rewind_claude")));
    sandbox.stage_binary("codex", Path::new(env!("CARGO_BIN_EXE_rewind_codex")));
    sandbox.stage_binary("opencode", Path::new(env!("CARGO_BIN_EXE_opencode_stub")));
    agy_stub::stage(&sandbox, env!("CARGO_BIN_EXE_agy_stub"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("rewind_reaches_agent", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let ws = text(
        &create_workstream(&mut j, &client, &project, "Rewinds").await,
        "/item/id",
    );

    for harness in HARNESSES {
        let name = harness.as_str();
        let id = said(
            &mut j,
            &client,
            &ws,
            harness,
            &["ALPHA", "BRAVO", "CHARLIE"],
        )
        .await;

        j.step(&format!("{name}: a rewind with no live process"));
        client.kill_session(id.clone()).await.expect("kill_session");
        let answer = rewind(&client, &id, 2).await;
        let remembers = ask(&client, &id, "DELTA").await;
        j.guard(
            &format!("{name} forgets the removed turns and keeps the one before"),
            answer.agent && remembers == ["ALPHA"],
            json!({ "answered": answer.json(), "remembers": remembers }),
        );

        j.step(&format!("{name}: a second rewind, while it runs"));
        ask(&client, &id, "ECHO").await;
        let answer = rewind(&client, &id, 3).await;
        let remembers = ask(&client, &id, "FOXTROT").await;
        j.guard(
            &format!("{name} forgets only what that rewind removed"),
            answer.agent && remembers == ["ALPHA", "DELTA"],
            json!({ "answered": answer.json(), "remembers": remembers }),
        );

        j.step(&format!("{name}: a rewind to the first message"));
        let answer = rewind(&client, &id, 1).await;
        let remembers = ask(&client, &id, "GOLF").await;
        let after = ask(&client, &id, "HOTEL").await;
        j.guard(
            &format!("{name} starts over"),
            answer.agent && remembers.is_empty() && after == ["GOLF"],
            json!({ "answered": answer.json(), "remembers": remembers, "after": after }),
        );
    }

    j.step("claude is rewound twice with nothing said between");
    let words = ["ALPHA", "BRAVO", "CHARLIE"];
    let id = said(&mut j, &client, &ws, Harness::Claude, &words).await;
    let first = rewind(&client, &id, 3).await;
    let second = rewind(&client, &id, 2).await;
    let remembers = ask(&client, &id, "DELTA").await;
    j.guard(
        "it forgets what both removed",
        first.agent && second.agent && remembers == ["ALPHA"],
        json!({ "first": first.json(), "second": second.json(), "remembers": remembers }),
    );

    j.step("claude refuses halfway through a rewind of several turns, with a message waiting");
    let id = said(&mut j, &client, &ws, Harness::Claude, &["ALPHA", "BRAVO"]).await;
    let events = resume(&client, &id).await;
    send(&client, &id, "CHARLIE WORKS_ON").await;
    until(events, |event| matches!(event, SessionEvent::Init { .. })).await;
    send(&client, &id, "DELTA waits").await;
    let answer = rewind(&client, &id, 2).await;
    let shown = chat(&mut j, &client, &id).await;
    let remembers = ask(&client, &id, "ECHO").await;
    j.guard(
        "the chat and claude both end at the turn before",
        answer.agent && shown == ["ALPHA"] && remembers == ["ALPHA"],
        json!({ "answered": answer.json(), "shown": shown, "remembers": remembers }),
    );

    j.step("a rewind to before claude's own summary, which claude cannot resume at");
    let id = said(&mut j, &client, &ws, Harness::Claude, &["ALPHA", "BRAVO"]).await;
    ask(&client, &id, "/compact").await;
    ask(&client, &id, "CHARLIE").await;
    let answer = rewind(&client, &id, 2).await;
    let shown = chat(&mut j, &client, &id).await;
    let remembers = ask(&client, &id, "DELTA").await;
    j.guard(
        "the chat is cut, and the answer says claude still remembers",
        !answer.live && !answer.agent && shown == ["ALPHA"] && remembers == ["CHARLIE"],
        json!({ "answered": answer.json(), "shown": shown, "remembers": remembers }),
    );

    for gap in ["NO_PARENT", "LOST_PARENT"] {
        j.step(&format!(
            "claude's history has a gap where the rewind would cut it: {gap}"
        ));
        let gapped = format!("BRAVO {gap}");
        let said_words = ["ALPHA", &gapped, "CHARLIE"];
        let id = said(&mut j, &client, &ws, Harness::Claude, &said_words).await;
        client.kill_session(id.clone()).await.expect("kill_session");
        let answer = rewind(&client, &id, 2).await;
        let shown = chat(&mut j, &client, &id).await;
        let remembers = ask(&client, &id, "DELTA").await;
        j.guard(
            "claude goes on with all it has, and the answer says so",
            !answer.agent && shown == ["ALPHA"] && remembers == ["BRAVO", "CHARLIE"],
            json!({ "answered": answer.json(), "shown": shown, "remembers": remembers }),
        );
    }

    for (marker, how) in [
        (
            "refuses",
            "claude refuses to resume at the row before the cut",
        ),
        (
            "silent",
            "claude says nothing when told to resume there, and exits later",
        ),
        (
            "closes",
            "claude closes its output when told to resume there, and exits later",
        ),
    ] {
        j.step(how);
        let id = said(&mut j, &client, &ws, Harness::Claude, &["ALPHA", "BRAVO"]).await;
        client.kill_session(id.clone()).await.expect("kill_session");
        let marker = sandbox.root.join("rewind-claude").with_extension(marker);
        std::fs::write(&marker, "").expect("have claude not take the row");
        let answer = rewind(&client, &id, 2).await;
        let remembers = ask(&client, &id, "CHARLIE").await;
        std::fs::remove_file(&marker).expect("have claude take rows again");
        let told = told_it_remembers(&mut j, &client, &id).await;
        let alone = !marker.with_extension("overlaps").exists();
        j.guard(
            "it goes on with all it has at once, and the answer and the chat say so",
            answer.refused.is_none()
                && !answer.agent
                && remembers == ["ALPHA", "BRAVO"]
                && told == 1
                && alone,
            json!({ "answered": answer.json(), "remembers": remembers, "told": told,
                "alone": alone }),
        );
    }

    let codex = |file: &str| sandbox.root.join("rewind-codex").with_extension(file);

    j.step("codex is restarted while a rewind still forks its thread");
    let id = said(&mut j, &client, &ws, Harness::Codex, &words).await;
    client.kill_session(id.clone()).await.expect("kill_session");
    std::fs::write(codex("hold"), "").expect("hold what codex answers");
    let rewinding = tokio::spawn({
        let (client, id) = (client.clone(), id.clone());
        async move { rewind(&client, &id, 2).await }
    });
    let held = eventually(IO, || codex("holding").exists()).await;
    let restarting = tokio::spawn({
        let (client, id) = (client.clone(), id.clone());
        async move {
            client
                .restart_session_stream(id, None, None, None)
                .await
                .is_ok()
        }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let waited = !restarting.is_finished();
    std::fs::remove_file(codex("hold")).expect("let codex go on");
    std::fs::remove_file(codex("holding")).ok();
    let answer = rewinding.await.expect("the rewind");
    let restarted = restarting.await.expect("the restart");
    let remembers = ask(&client, &id, "DELTA").await;
    j.guard(
        "the restart goes on from the fork",
        held && waited && answer.agent && restarted && remembers == ["ALPHA"],
        json!({ "held": held, "waited": waited, "answered": answer.json(),
            "restarted": restarted, "remembers": remembers }),
    );

    j.step("the server dies after claude rewound in place, before the next message");
    let in_place = said(&mut j, &client, &ws, Harness::Claude, &words).await;
    let live = rewind(&client, &in_place, 2).await.live;
    let owed = said(&mut j, &client, &ws, Harness::Codex, &words).await;
    std::fs::write(codex("paginated"), "").expect("have codex start newer threads");
    let steered = said(&mut j, &client, &ws, Harness::Codex, &words).await;
    let events = resume(&client, &steered).await;
    send(&client, &steered, "DELTA WORKS_ON").await;
    until(events, |event| {
        matches!(event, SessionEvent::ToolUse { .. })
    })
    .await;
    send(&client, &steered, "ECHO joins").await;
    let joined = eventually(IO, || codex("steered").exists()).await;
    let db = || {
        rusqlite::Connection::open(sandbox.app_data.join("hyprlayer.db")).expect("open the store")
    };
    db().execute_batch(
        "CREATE TRIGGER no_cut BEFORE INSERT ON session_events WHEN NEW.kind = 'rewound'
         BEGIN SELECT RAISE(FAIL, 'stopped here'); END",
    )
    .expect("stop at the chat's cut");
    let uncut = rewind(&client, &steered, 2).await.refused.is_some();
    let mut failed = Vec::new();
    for harness in [Harness::Claude, Harness::Codex] {
        let id = said(&mut j, &client, &ws, harness, &words).await;
        let refused = rewind(&client, &id, 2).await.refused;
        let resumed = client.resume_session_stream(id.clone(), None, None, None, None);
        let waits = resumed.await.is_err();
        failed.push((harness.as_str(), id, refused, waits));
    }
    let echoed = chat(&mut j, &client, &steered).await.contains(&"ECHO");
    db().execute_batch("DROP TRIGGER no_cut")
        .expect("let the chat be cut");
    let mut heard = Vec::new();
    for (_, id, ..) in &failed {
        heard.push(ask(&client, id, "DELTA").await);
    }
    let ahead = said(&mut j, &client, &ws, Harness::Codex, &words).await;
    std::fs::write(codex("hold"), "").expect("hold what codex answers");
    let mut cutting = Vec::new();
    let mut held = 0;
    for (id, user_turn) in [(&owed, 3), (&ahead, 2)] {
        let (client, id) = (client.clone(), id.clone());
        cutting.push(tokio::spawn(async move {
            client
                .rewind_session_stream(id, user_turn, None)
                .await
                .is_ok()
        }));
        held += usize::from(eventually(IO, || codex("holding").exists()).await);
        std::fs::remove_file(codex("holding")).ok();
    }
    let crashed = server.crash().await;
    cutting.iter().for_each(tokio::task::JoinHandle::abort);
    std::fs::remove_file(codex("hold")).expect("let codex go on");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let shown = chat(&mut j, &client, &in_place).await;
    let remembers = ask(&client, &in_place, "DELTA").await;
    j.guard(
        "claude's next launch leaves the removed turns out",
        live && crashed && shown == ["ALPHA"] && remembers == ["ALPHA"],
        json!({ "live": live, "shown": shown, "remembers": remembers }),
    );

    j.step("the server died between the chat's cut and codex's, and the person rewinds again");
    let shown = chat(&mut j, &client, &owed).await;
    let answer = rewind(&client, &owed, 2).await;
    let remembers = ask(&client, &owed, "DELTA").await;
    j.guard(
        "one launch carries out both cuts",
        shown == ["ALPHA", "BRAVO"] && answer.agent && remembers == ["ALPHA"],
        json!({ "shown": shown, "answered": answer.json(), "remembers": remembers }),
    );

    j.step("the server died after codex cut its thread, before the chat was cut");
    let shown = chat(&mut j, &client, &ahead).await;
    let remembers = ask(&client, &ahead, "DELTA").await;
    j.guard(
        "the next start finishes the rewind",
        held == 2 && shown == ["ALPHA"] && remembers == ["ALPHA"],
        json!({ "held": held, "shown": shown, "remembers": remembers }),
    );

    j.step("the server died after codex cut its thread and a message it had read was logged");
    let shown = chat(&mut j, &client, &steered).await;
    let remembers = ask(&client, &steered, "FOXTROT").await;
    j.guard(
        "the next start finishes that rewind too",
        joined && uncut && echoed && shown == ["ALPHA"] && remembers == ["ALPHA"],
        json!({ "joined": joined, "uncut": uncut, "echoed": echoed, "shown": shown,
            "remembers": remembers }),
    );

    for ((name, id, refused, waits), heard) in failed.into_iter().zip(heard) {
        j.step(&format!(
            "{name} cut its turns, the chat's cut failed, and the server died after the next message"
        ));
        let shown = chat(&mut j, &client, &id).await;
        let remembers = ask(&client, &id, "ECHO").await;
        j.guard(
            "the message stays, and the chat and the agent agree",
            refused.is_some()
                && waits
                && heard == ["ALPHA"]
                && shown == ["ALPHA", "DELTA"]
                && remembers == shown,
            json!({ "refused": refused, "waitsForTheCut": waits, "heard": heard, "shown": shown, "remembers": remembers }),
        );
    }

    j.step("an older server went on with a chat whose rewind it never finished");
    let id = said(&mut j, &client, &ws, Harness::Codex, &words).await;
    client
        .restart_session_stream(id.clone(), None, None, None)
        .await
        .expect("restart_session");
    ask(&client, &id, "DELTA").await;
    let crashed = server.crash().await;
    db().execute(
        "INSERT INTO asked_rewinds (session_id, cutoff, waiting, asked_at)
         SELECT session_id, seq, '[]', created_at FROM session_events
          WHERE session_id = ?1 AND kind = 'userMessage' ORDER BY seq LIMIT 1 OFFSET 2",
        [&id],
    )
    .expect("leave the rewind asked for");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let shown = chat(&mut j, &client, &id).await;
    let remembers = ask(&client, &id, "ECHO").await;
    let all = ["ALPHA", "BRAVO", "CHARLIE", "DELTA"];
    j.guard(
        "its turns stay",
        crashed && shown == all && remembers == all,
        json!({ "shown": shown, "remembers": remembers }),
    );

    j.step("codex in auto keeps user reviewer across start and rewind fork");
    let reviewers_log = codex("reviewers");
    let _ = std::fs::remove_file(&reviewers_log);
    let _ = std::fs::remove_file(codex("paginated"));
    let (auto_session, _, _, auto_events) = client
        .start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "ALPHA".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Codex),
                permission_mode: Some(PermissionMode::Auto),
                ..Default::default()
            },
        )
        .await
        .expect("start codex auto session");
    j.call(
        &client,
        Request::LaunchAndConverse {
            session_id: auto_session.id.clone(),
        },
    )
    .await
    .expect("launch codex auto");
    until(auto_events, |event| {
        matches!(event, SessionEvent::TurnDone { .. })
    })
    .await;
    ask(&client, &auto_session.id, "BRAVO").await;
    client
        .kill_session(auto_session.id.clone())
        .await
        .expect("kill codex auto");
    let forked = rewind_with_mode(&client, &auto_session.id, 2, Some(PermissionMode::Auto)).await;
    let forked_remembers = ask(&client, &auto_session.id, "CHARLIE").await;
    let recorded: Vec<String> = std::fs::read_to_string(&reviewers_log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    j.guard(
        "codex auto start and rewind fork both get user reviewer",
        forked.agent
            && forked_remembers == ["ALPHA"]
            && recorded.iter().any(|r| r == "thread/start:user")
            && recorded.iter().any(|r| r == "thread/fork:user")
            && !recorded.iter().any(|r| r.ends_with(":auto_review")),
        json!({
            "answered": forked.json(),
            "remembers": forked_remembers,
            "reviewers": recorded,
        }),
    );

    server.shutdown(&client).await;
    j.finish();
}

struct Answer {
    live: bool,
    agent: bool,
    refused: Option<String>,
}

impl Answer {
    fn json(&self) -> Value {
        json!({ "inPlace": self.live, "agentRewound": self.agent, "refused": self.refused })
    }
}

async fn said(
    j: &mut Journey,
    client: &Arc<RpcClient>,
    ws: &str,
    harness: Harness,
    words: &[&str],
) -> String {
    let (first, rest) = words.split_first().expect("a first message");
    let (session, _, _, events) = client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            first.to_string(),
            vec![],
            StreamStartOpts {
                harness: Some(harness),
                model: (harness == Harness::Opencode).then(|| "opencode/stub-free".into()),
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
    until(events, |event| {
        matches!(event, SessionEvent::TurnDone { .. })
    })
    .await;
    for word in rest {
        ask(client, &session.id, word).await;
    }
    session.id
}

async fn rewind(client: &RpcClient, id: &str, user_turn: u32) -> Answer {
    rewind_with_mode(client, id, user_turn, None).await
}

async fn rewind_with_mode(
    client: &RpcClient,
    id: &str,
    user_turn: u32,
    permission_mode: Option<PermissionMode>,
) -> Answer {
    let request = StreamRequest::RewindSession {
        session_id: id.to_string(),
        user_turn,
        permission_mode,
        echo_user_messages: true,
        with_meta: false,
        all_partials: false,
    };
    match client.open_session_stream(request).await {
        Ok((
            StreamResponse::RewindSession {
                live_rewound,
                agent_rewound,
                ..
            },
            ..,
        )) => Answer {
            live: live_rewound,
            agent: agent_rewound,
            refused: None,
        },
        Ok(_) => panic!("rewind_session answered as another stream"),
        Err(refused) => Answer {
            live: false,
            agent: false,
            refused: Some(refused.code),
        },
    }
}

async fn resume(client: &RpcClient, id: &str) -> EventStream<SessionEvent> {
    client
        .resume_session_stream(id.to_string(), None, None, None, None)
        .await
        .expect("resume_session")
        .3
}

async fn send(client: &RpcClient, id: &str, said: &str) {
    client
        .send_user_message(
            id.to_string(),
            said.to_string(),
            Vec::new(),
            None,
            Some(uuid::Uuid::new_v4().to_string()),
            None,
        )
        .await
        .expect("send_user_message");
}

async fn ask(client: &RpcClient, id: &str, word: &str) -> Vec<&'static str> {
    let mut events = resume(client, id).await;
    let said = match word.starts_with('/') {
        true => word.to_string(),
        false => format!("{word} E2E_RECALL"),
    };
    send(client, id, &said).await;
    let reply = async {
        let (mut echoed, mut reply) = (false, String::new());
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::UserMessage { text, .. } => echoed |= text.contains(word),
                SessionEvent::AssistantText { text, .. } if echoed => reply.push_str(&text),
                SessionEvent::TurnDone { .. } if echoed => break,
                _ => {}
            }
        }
        reply
    };
    let reply = tokio::time::timeout(IO, reply).await;
    words_in(&reply.unwrap_or_default())
}

fn words_in(text: &str) -> Vec<&'static str> {
    let mut found: Vec<_> = WORDS
        .iter()
        .filter_map(|word| Some((text.find(word)?, *word)))
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, word)| word).collect()
}

async fn until(mut events: EventStream<SessionEvent>, stop: impl Fn(&SessionEvent) -> bool) {
    let seen = async {
        while let Some(event) = events.recv().await {
            if stop(&event) {
                return true;
            }
        }
        false
    };
    assert!(
        tokio::time::timeout(IO, seen).await.unwrap_or(false),
        "the awaited event never came"
    );
}

async fn log(j: &mut Journey, client: &RpcClient, id: &str) -> Vec<Value> {
    let request = Request::GetSessionLog {
        session_id: id.to_string(),
    };
    let log = j.call(client, request).await.expect("get_session_log");
    log.as_array().cloned().unwrap_or_default()
}

async fn told_it_remembers(j: &mut Journey, client: &RpcClient, id: &str) -> usize {
    let log = log(j, client, id).await;
    log.iter()
        .filter(|row| text(row, "/event/kind") == "protocolError")
        .filter(|row| text(row, "/event/detail").contains("still remembers"))
        .count()
}

async fn chat(j: &mut Journey, client: &RpcClient, id: &str) -> Vec<&'static str> {
    let said: Vec<String> = (log(j, client, id).await.iter())
        .filter(|row| text(row, "/event/kind") == "userMessage")
        .map(|row| text(row, "/event/text"))
        .collect();
    words_in(&said.join(" "))
}
