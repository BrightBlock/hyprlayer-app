use std::io::{ErrorKind, Read};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};
use hyprlayer_server::client::RpcClient;

const REACHED: Duration = Duration::from_secs(60);
const ENDED: Duration = Duration::from_secs(20);
// WHY: a released desktop's `wait_for_socket_gone` and `spawn_server` budgets (supervisor.rs at
// v0.10.0), which a server must fit whatever desktop restarts it.
const RELEASED_GONE_POLLS: u32 = 10;
const RELEASED_GONE_DELAY: Duration = Duration::from_millis(100);
const RELEASED_SPAWNS: u32 = 5;
const RELEASED_SPAWN_DELAY: Duration = Duration::from_secs(1);
const RELEASED_LOCK_BUDGET: Duration = Duration::from_secs(4);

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

struct Syncing {
    first: TcpStream,
    accepted: mpsc::Receiver<TcpStream>,
}

impl Syncing {
    fn all_closed(self) -> bool {
        let deadline = Instant::now() + ENDED;
        std::iter::once(self.first)
            .chain(self.accepted.try_iter())
            .all(|mut stream| closed_within(&mut stream, deadline))
    }
}

async fn shared_dir(j: &mut Journey, client: &RpcClient, project: &str) -> PathBuf {
    let seed = j
        .call(
            client,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.to_string()),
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
        .call(client, Request::ResolveDocPath { id })
        .await
        .expect("resolve_doc_path");
    PathBuf::from(text(&resolved, ""))
        .ancestors()
        .nth(2)
        .expect("<shared>/<type>/<file>")
        .to_path_buf()
}

async fn sync_to_hung_remote(
    j: &mut Journey,
    sandbox: &Sandbox,
    server: &Server,
    client: &RpcClient,
    project: String,
) -> Syncing {
    j.step("a thoughts sync reaches a remote that never answers");
    let shared = shared_dir(j, client, &project).await;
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
            .map(|first| Syncing { first, accepted })
    })
    .await
    .expect("wait for the remote");
    j.guard(
        "the sync's git connects to the remote",
        first.is_some(),
        json!({ "connected": first.is_some() }),
    );
    first.expect("the sync reached the remote")
}

async fn socket_gone(socket: &Path) -> bool {
    for _ in 0..RELEASED_GONE_POLLS {
        if hyprlayer_server::socket::connect(socket).await.is_err() {
            return true;
        }
        tokio::time::sleep(RELEASED_GONE_DELAY).await;
    }
    false
}

// WHY: the stopped server outlives its lock while it finishes the sync, so the lock, not its exit, is
// what a desktop's spawn waits on.
async fn lock_freed(lock: &Path) -> Option<Duration> {
    let started = Instant::now();
    while started.elapsed() < RELEASED_LOCK_BUDGET {
        let free = std::fs::OpenOptions::new()
            .write(true)
            .open(lock)
            .is_ok_and(|file| file.try_lock().is_ok());
        if free {
            return Some(started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

async fn respawn(sandbox: &Sandbox) -> (Option<Server>, Vec<String>) {
    let mut outcomes = Vec::new();
    for attempt in 0..RELEASED_SPAWNS {
        if attempt > 0 {
            tokio::time::sleep(RELEASED_SPAWN_DELAY).await;
        }
        match Server::try_start(sandbox, &format!("respawn-{attempt}")).await {
            Ok(server) => {
                outcomes.push("served".to_string());
                return (Some(server), outcomes);
            }
            Err(said) if said.contains("runtime_in_use") => outcomes.push("runtime_in_use".into()),
            Err(said) => {
                outcomes.push(format!("exited {}", said.trim()));
                return (None, outcomes);
            }
        }
    }
    (None, outcomes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_on_stop() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("sync_on_stop", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let syncing = sync_to_hung_remote(&mut j, &sandbox, &server, &client, project).await;

    j.step("stopping the server ends the sync's git");
    let stopped = server.shutdown(&client).await;
    let ended = tokio::task::spawn_blocking(move || syncing.all_closed())
        .await
        .expect("watch the remote");
    j.guard(
        "the server exits and every connection the sync opened is closed",
        stopped.status.success() && ended,
        json!({ "exited": stopped.status.success(), "connectionsClosed": ended }),
    );
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_during_sync() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("restart_during_sync", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let syncing = sync_to_hung_remote(&mut j, &sandbox, &server, &client, project).await;

    j.step("a released desktop restarts the server while the sync runs");
    let socket = server.socket().to_path_buf();
    let asked = Instant::now();
    client.request_shutdown().await.expect("request a shutdown");
    let gone = socket_gone(&socket).await;
    let gone_at = asked.elapsed();
    let freed_after = lock_freed(&sandbox.app_data.join(".runtime.lock")).await;
    let ((respawned, outcomes), ended) = tokio::join!(respawn(&sandbox), async {
        tokio::task::spawn_blocking(move || syncing.all_closed())
            .await
            .expect("watch the remote")
    });
    let exited = server.exited(ENDED).await.is_some();
    // WHY: a debug server hashes itself before it takes the lock, which spreads these spawns past a
    // released desktop's; the lock's own release says what that desktop would see.
    let freed_in_budget = freed_after.is_some();
    println!(
        "restart_during_sync: socket gone after {gone_at:?}, lock freed {freed_after:?} later, \
         spawns {outcomes:?}; a released desktop sees {}",
        match freed_in_budget && respawned.is_some() {
            true => "it connects",
            false => "\"Hyprlayer is already running\"",
        }
    );
    j.guard(
        "the socket goes within a released desktop's wait, and the profile lock frees before its last spawn",
        gone && freed_in_budget,
        json!({ "socketGone": gone, "lockFreedInBudget": freed_in_budget }),
    );
    j.guard(
        "a spawn serves the profile, and the stopped server exits once the sync's git has ended",
        respawned.is_some() && ended && exited,
        json!({ "served": respawned.is_some(), "connectionsClosed": ended, "exited": exited }),
    );
    if let Some(respawned) = respawned {
        let fresh = respawned.connect().await;
        assert!(
            fresh.call(Request::ListAllWorkstreams {}).await.is_ok(),
            "the respawned server answers once the stopped one has exited"
        );
        let client = respawned.client();
        let stopped = respawned.shutdown(&client).await;
        assert!(stopped.status.success(), "the respawned server stops");
    }
    j.finish();
}

const LOCAL_NOTES: usize = 60;
// WHY: each pick of the rebase updates HEAD, so a hook that sleeps on that update keeps the rebase
// running well past a stop's 8 s window on any machine.
const SLOW_REBASE_HOOK: &str = "#!/bin/sh\n[ \"$1\" = committed ] && [ -d .git/rebase-merge ] && grep -q ' HEAD$' && sleep 0.25\nexit 0\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_cut_mid_rebase() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("sync_cut_mid_rebase", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;

    j.step("a sync must rebase local notes onto a teammate's");
    let shared = shared_dir(&mut j, &client, &project).await;
    let thoughts = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--show-toplevel"]));
    let git_dir = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--absolute-git-dir"]));
    let remote = sandbox.root.join("thoughts-remote.git");
    sandbox.git(
        &sandbox.root,
        &[
            "init",
            "--quiet",
            "--bare",
            "-b",
            "main",
            &remote.to_string_lossy(),
        ],
    );
    sandbox.git(
        &shared,
        &["remote", "add", "origin", &remote.to_string_lossy()],
    );
    j.call(
        &client,
        Request::SyncThoughts {
            path: project.clone(),
            message: None,
        },
    )
    .await
    .expect("the first sync");
    let mate = sandbox.root.join("teammate");
    sandbox.git(
        &sandbox.root,
        &[
            "clone",
            "--quiet",
            &remote.to_string_lossy(),
            &mate.to_string_lossy(),
        ],
    );
    std::fs::write(mate.join("teammate.md"), "# a teammate's note\n").expect("write a note");
    sandbox.git(&mate, &["add", "-A"]);
    sandbox.git(
        &mate,
        &[
            "-c",
            "user.name=mate",
            "-c",
            "user.email=mate@example.com",
            "commit",
            "--quiet",
            "-m",
            "teammate",
        ],
    );
    sandbox.git(&mate, &["push", "--quiet", "origin", "HEAD:main"]);
    let notes = shared.join("local");
    std::fs::create_dir_all(&notes).expect("create a dir");
    (0..LOCAL_NOTES).for_each(|i| {
        std::fs::write(notes.join(format!("n{i}.md")), format!("note {i}\n"))
            .expect("write a note");
        sandbox.git(&thoughts, &["add", "-A"]);
        sandbox.git(
            &thoughts,
            &[
                "-c",
                "user.name=e2e",
                "-c",
                "user.email=e2e@example.com",
                "commit",
                "--quiet",
                "-m",
                &format!("note {i}"),
            ],
        );
    });
    let hooks = sandbox.root.join("thoughts-hooks");
    std::fs::create_dir_all(&hooks).expect("create the hooks dir");
    sandbox.write_script(&hooks.join("reference-transaction"), SLOW_REBASE_HOOK);
    sandbox.git(
        &thoughts,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    );

    j.step("the server stops while the sync rebases");
    let syncing = server.client();
    let call = project.clone();
    tokio::spawn(async move {
        let _ = syncing
            .call(Request::SyncThoughts {
                path: call,
                message: None,
            })
            .await;
    });
    let rebase = git_dir.join("rebase-merge");
    let waited = Instant::now();
    while !rebase.exists() && waited.elapsed() < REACHED {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let rebasing = rebase.exists();
    client.request_shutdown().await.expect("request a shutdown");
    let exited = server
        .exited(REACHED)
        .await
        .is_some_and(|status| status.success());
    let left = rebase.exists() || git_dir.join("index.lock").exists();
    let on_branch =
        std::fs::read_to_string(git_dir.join("HEAD")).is_ok_and(|head| head.starts_with("ref: "));
    j.guard(
        "the stopped server lets the sync's rebase finish, and leaves its branch checked out",
        rebasing && exited && !left && on_branch,
        json!({ "rebasing": rebasing, "exited": exited, "rebaseLeft": left, "onBranch": on_branch }),
    );

    j.step("the next server syncs every note");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let again = client
        .call(Request::SyncThoughts {
            path: project,
            message: None,
        })
        .await
        .map(|_| ())
        .map_err(|e| e.message);
    let pushed = sandbox
        .git(&remote, &["ls-tree", "-r", "--name-only", "main"])
        .lines()
        .filter(|path| path.contains("/local/n"))
        .count();
    let on_disk = std::fs::read_dir(&notes)
        .map(|dir| dir.count())
        .unwrap_or(0);
    j.guard(
        "the sync succeeds with every local note on disk and on the remote",
        again.is_ok() && pushed == LOCAL_NOTES && on_disk == LOCAL_NOTES,
        json!({ "synced": again.is_ok(), "allPushed": pushed == LOCAL_NOTES, "allOnDisk": on_disk == LOCAL_NOTES }),
    );
    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "the second server stops");
    j.finish();
}
