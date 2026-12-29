use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::{Harness, SessionEvent, Stage};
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
    let sandbox = Sandbox::new();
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

    j.step("the server dies after claude rewound in place, before the next message");
    let in_place = said(&mut j, &client, &ws, Harness::Claude, &words).await;
    let live = rewind(&client, &in_place, 2).await.live;
    let owed = said(&mut j, &client, &ws, Harness::Codex, &words).await;
    let codex = |file: &str| sandbox.root.join("rewind-codex").with_extension(file);
    std::fs::write(codex("paginated"), "").expect("have codex start newer threads");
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
    let request = StreamRequest::RewindSession {
        session_id: id.to_string(),
        user_turn,
        permission_mode: None,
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

async fn chat(j: &mut Journey, client: &RpcClient, id: &str) -> Vec<&'static str> {
    let log = j
        .call(
            client,
            Request::GetSessionLog {
                session_id: id.to_string(),
            },
        )
        .await
        .expect("get_session_log");
    let said: Vec<String> = (log.as_array().into_iter().flatten())
        .filter(|row| text(row, "/event/kind") == "userMessage")
        .map(|row| text(row, "/event/text"))
        .collect();
    words_in(&said.join(" "))
}
