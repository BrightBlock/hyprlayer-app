//! While one client archives a workstream, another hears it archiving until the list drops it,
//! and hears it cleared when the archive fails.
#![cfg(unix)] // windows: its Archive script runs `/bin/sh`

use std::time::Duration;

use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{events_until, json, text, Journey, Request, RuntimeEvent, Sandbox, Server};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::events::TARGETED_EVENTS;
use tokio::sync::mpsc::Receiver;

/// Holds the archive until the test drops `$HOME/archive-gate`, then exits with its contents.
const SETTINGS: &str = r#"[scripts]
archive = 'while [ ! -f "$HOME/archive-gate" ]; do sleep 0.1; done; code=$(cat "$HOME/archive-gate"); rm -f "$HOME/archive-gate"; exit $code'
"#;

const IO: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workstream_archiving() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".hyprlayer/settings.toml", SETTINGS),
        ],
    );
    let gate = sandbox.home.join("archive-gate");
    let mut j = Journey::new("workstream_archiving", &sandbox);
    let server = Server::start(&sandbox).await;
    let a = server.client();
    let b = server.connect().await;
    let mut rx = b
        .take_events()
        .expect("the watching desktop's runtime events");
    for (c, id) in [(&a, "desktop-a"), (&b, "desktop-b")] {
        j.call(
            c,
            Request::AnnounceClient {
                client_id: id.into(),
                device: format!("device-{id}"),
                capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
            },
        )
        .await
        .expect("announce_client");
    }
    let project = onboard_and_import(&mut j, &a, &sandbox, &repo).await;
    let ws = text(
        &create_workstream(&mut j, &a, &project, "Archive me").await,
        "/item/id",
    );
    j.alias(&ws, "$WS");
    while rx.try_recv().is_ok() {}

    j.step("A's archive holds in its script, and fails");
    let failing = archive(&a, &ws);
    let started = archiving(&mut rx, &ws, true).await;
    let listed_during = listed(&b, &ws).await;
    j.guard(
        "B hears the workstream archiving while it is still listed",
        started && listed_during,
        json!({ "archiving": started, "listed": listed_during }),
    );
    std::fs::write(&gate, "1").expect("fail the archive script");
    let failed = failing.await.expect("archive task");
    let cleared = archiving(&mut rx, &ws, false).await;
    let listed_after = listed(&b, &ws).await;
    j.guard(
        "the archive fails, and B hears it cleared with the row still listed",
        failed.is_err() && cleared && listed_after,
        json!({ "failed": failed.is_err(), "cleared": cleared, "listed": listed_after }),
    );

    j.step("A archives again, and it succeeds");
    let passing = archive(&a, &ws);
    let started = archiving(&mut rx, &ws, true).await;
    std::fs::write(&gate, "0").expect("pass the archive script");
    let done = passing.await.expect("archive task");
    let changed = |e: &RuntimeEvent| matches!(e, RuntimeEvent::WorkstreamsChanged { project_path } if *project_path == project);
    let heard = events_until(&mut rx, IO, changed).await.iter().any(changed);
    let listed_after = listed(&b, &ws).await;
    j.guard(
        "B hears it archiving, then WorkstreamsChanged, and the row leaves the list",
        started && done.is_ok() && heard && !listed_after,
        json!({ "archiving": started, "archived": done.is_ok(), "heard": heard, "listed": listed_after }),
    );
    j.finish();
}

fn archive(c: &std::sync::Arc<RpcClient>, ws: &str) -> tokio::task::JoinHandle<Result<(), String>> {
    let (c, ws) = (c.clone(), ws.to_string());
    tokio::spawn(async move {
        c.archive_workstream(ws, false)
            .await
            .map(|_| ())
            .map_err(|e| e.message)
    })
}

/// Whether `WorkstreamArchiving { archiving: want }` for `ws` arrives within `IO`.
async fn archiving(rx: &mut Receiver<RuntimeEvent>, ws: &str, want: bool) -> bool {
    let hit = |e: &RuntimeEvent| {
        matches!(e, RuntimeEvent::WorkstreamArchiving { workstream_id, archiving, .. }
            if workstream_id == ws && *archiving == want)
    };
    events_until(rx, IO, hit).await.iter().any(hit)
}

async fn listed(c: &RpcClient, ws: &str) -> bool {
    c.list_all_workstreams()
        .await
        .expect("list_all_workstreams")
        .iter()
        .any(|w| w.item.id == ws)
}
