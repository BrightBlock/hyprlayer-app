use std::io::{ErrorKind, Read};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};

const REACHED: Duration = Duration::from_secs(60);
const ENDED: Duration = Duration::from_secs(10);

// WHY: a remote that accepts and never answers keeps the sync's `git` waiting, and its connection
// closes only when that process ends, so the remote sees whether a stop ended it.
fn hung_remote() -> (String, mpsc::Receiver<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the remote");
    let url = format!(
        "http://{}/thoughts.git",
        listener.local_addr().expect("the remote's address")
    );
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if tx.send(stream).is_err() {
                return;
            }
        }
    });
    (url, rx)
}

fn closed_within(stream: &mut TcpStream, deadline: Instant) -> bool {
    let mut buf = [0u8; 4096];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        stream
            .set_read_timeout(Some(left))
            .expect("set the read timeout");
        match stream.read(&mut buf) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return false;
            }
            Err(_) => return true,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_on_stop() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("sync_on_stop", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;

    j.step("a thoughts sync reaches a remote that never answers");
    let seed = j
        .call(
            &client,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.clone()),
                    scope: "shared".into(),
                    doc_type: "note".into(),
                    title: "Seed".into(),
                    date: "2026-01-01".into(),
                    ticket: None,
                    tags: vec![],
                },
            },
        )
        .await
        .expect("create_doc");
    let id = text(&seed, "/id");
    j.alias(&id, "$DOC");
    let resolved = j
        .call(&client, Request::ResolveDocPath { id })
        .await
        .expect("resolve_doc_path");
    let shared = PathBuf::from(text(&resolved, ""))
        .ancestors()
        .nth(2)
        .expect("<shared>/<type>/<file>")
        .to_path_buf();
    let (url, accepted) = hung_remote();
    sandbox.git(&shared, &["remote", "add", "origin", &url]);
    std::fs::write(shared.join("notes/unsynced.md"), "# unsynced\n").expect("write a doc");
    let syncing = server.client();
    tokio::spawn(async move {
        let _ = syncing
            .call(Request::SyncThoughts {
                path: project,
                message: None,
            })
            .await;
    });
    let first = tokio::task::spawn_blocking(move || {
        accepted
            .recv_timeout(REACHED)
            .ok()
            .map(|first| (first, accepted))
    })
    .await
    .expect("wait for the remote");
    j.guard(
        "the sync's git connects to the remote",
        first.is_some(),
        json!({ "connected": first.is_some() }),
    );
    let (first, accepted) = first.expect("the sync reached the remote");

    j.step("stopping the server ends the sync's git");
    let stopped = server.shutdown(&client).await;
    let ended = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + ENDED;
        std::iter::once(first)
            .chain(accepted.try_iter())
            .all(|mut stream| closed_within(&mut stream, deadline))
    })
    .await
    .expect("watch the remote");
    j.guard(
        "the server exits and every connection the sync opened is closed",
        stopped.status.success() && ended,
        json!({ "exited": stopped.status.success(), "connectionsClosed": ended }),
    );
    j.finish();
}
