use std::io::{ErrorKind, Read};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const REACHED: Duration = Duration::from_secs(60);
const ENDED: Duration = Duration::from_secs(20);
// WHY: the stopped server exits only once the sync's slowed rebase ends, which takes about a minute
// on a loaded Windows host; it stays under the sync's 300 s timeout.
const REBASED: Duration = Duration::from_secs(240);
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
    shared: PathBuf,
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
        accepted.recv_timeout(REACHED).ok().map(|first| Syncing {
            shared,
            first,
            accepted,
        })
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
        .exited(REBASED)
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

fn commit(sandbox: &Sandbox, dir: &Path, message: &str) {
    sandbox.git(dir, &["add", "-A"]);
    sandbox.git(
        dir,
        &[
            "-c",
            "user.name=e2e",
            "-c",
            "user.email=e2e@example.com",
            "commit",
            "--quiet",
            "-m",
            message,
        ],
    );
}

fn git_may_fail(sandbox: &Sandbox, dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new(&sandbox.git)
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=e2e", "-c", "user.email=e2e@example.com"])
        .args(args)
        .env_clear()
        .envs(sandbox.server_env())
        .output()
        .is_ok_and(|out| out.status.success())
}

fn snapshot(sandbox: &Sandbox, thoughts: &Path, git_dir: &Path, file: &Path) -> Value {
    json!({
        "head": std::fs::read_to_string(git_dir.join("HEAD")).ok(),
        "status": sandbox.git(thoughts, &["status", "--porcelain"]),
        "file": std::fs::read_to_string(file).ok(),
        "rebasing": git_dir.join("rebase-merge").exists(),
    })
}

fn unsettled(synced: &Result<(), String>) -> bool {
    synced
        .as_ref()
        .err()
        .is_some_and(|code| code == "thoughts_unsettled")
}

async fn sync(client: &RpcClient, project: &str) -> Result<(), String> {
    client
        .call(Request::SyncThoughts {
            path: project.to_string(),
            message: None,
        })
        .await
        .map(|_| ())
        .map_err(|e| e.code)
}

async fn remedy(client: &RpcClient, project: &str) -> Option<String> {
    client
        .call(Request::SyncThoughts {
            path: project.to_string(),
            message: None,
        })
        .await
        .err()
        .filter(|e| e.code == "thoughts_unsettled")
        .and_then(|e| e.remedy)
}

fn bare_remote(sandbox: &Sandbox) -> PathBuf {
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
    remote
}

struct Shared {
    server: Server,
    client: std::sync::Arc<RpcClient>,
    project: String,
    shared: PathBuf,
    thoughts: PathBuf,
    remote: PathBuf,
    mate: PathBuf,
}

async fn shared_with_teammate(j: &mut Journey, sandbox: &Sandbox, plan: &str) -> Shared {
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = Server::start(sandbox).await;
    let client = server.client();
    let project = onboard_and_import(j, &client, sandbox, &repo).await;

    j.step("the thoughts repo syncs a plan to a remote a teammate shares");
    let shared = shared_dir(j, &client, &project).await;
    let thoughts = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--show-toplevel"]));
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
    std::fs::write(shared.join("plan.md"), plan).expect("write the plan");
    sync(&client, &project).await.expect("the first sync");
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
    Shared {
        server,
        client,
        project,
        shared,
        thoughts,
        remote,
        mate,
    }
}

fn behind_gitfile(sandbox: &Sandbox, thoughts: &Path) -> PathBuf {
    let moved = sandbox.root.join("thoughts-git");
    std::fs::rename(thoughts.join(".git"), &moved).expect("move the git dir");
    std::fs::write(
        thoughts.join(".git"),
        format!("gitdir: {}\n", moved.to_string_lossy().replace('\\', "/")),
    )
    .expect("write the gitfile");
    PathBuf::from(sandbox.git(thoughts, &["rev-parse", "--absolute-git-dir"]))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_refuses_unsettled_repo() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("sync_refuses_unsettled_repo", &sandbox);
    let Shared {
        server,
        client,
        project,
        shared,
        thoughts,
        remote,
        mate,
    } = shared_with_teammate(&mut j, &sandbox, "# plan\n\nline one\n").await;
    let plan = shared.join("plan.md");
    let mate_plan = PathBuf::from(sandbox.git(&mate, &["ls-files", "--full-name", "*plan.md"]));
    let mate_plan = mate.join(mate_plan);
    let teammate_push = |file: &Path, body: &str, message: &str| {
        sandbox.git(&mate, &["pull", "--quiet", "--rebase", "origin", "main"]);
        std::fs::write(file, body).expect("write the teammate's file");
        commit(&sandbox, &mate, message);
        sandbox.git(&mate, &["push", "--quiet", "origin", "HEAD:main"]);
    };

    j.step("the user is resolving a conflict in their own rebase when the app syncs");
    std::fs::write(&plan, "# plan\n\nline one, as I wrote it\n").expect("edit the plan");
    commit(&sandbox, &thoughts, "my plan edit");
    teammate_push(
        &mate_plan,
        "# plan\n\nline one, as the teammate wrote it\n",
        "theirs",
    );
    let stopped = !git_may_fail(&sandbox, &thoughts, &["pull", "--rebase", "origin", "main"]);
    let resolution = "# plan\n\nline one, as we agreed\n";
    std::fs::write(&plan, resolution).expect("resolve the conflict");
    let git_dir = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--absolute-git-dir"]));
    let before = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    let refused = sync(&client, &project).await;
    let after = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    j.guard(
        "a sync refuses a rebase the user is resolving, and leaves their resolution as it was",
        stopped && unsettled(&refused) && before == after,
        json!({ "userStopped": stopped, "refused": unsettled(&refused), "untouched": before == after }),
    );

    j.step("the user finishes their rebase, and the app syncs it");
    sandbox.git(&thoughts, &["add", "-A"]);
    let continued = git_may_fail(
        &sandbox,
        &thoughts,
        &["-c", "core.editor=true", "rebase", "--continue"],
    );
    let synced = sync(&client, &project).await;
    let pushed = sandbox.git(
        &remote,
        &[
            "show",
            &format!(
                "main:{}",
                mate_plan
                    .strip_prefix(&mate)
                    .expect("in the clone")
                    .to_string_lossy()
                    .replace('\\', "/")
            ),
        ],
    );
    j.guard(
        "once the user finishes the rebase, the sync pushes their resolution",
        continued && synced.is_ok() && pushed.trim() == resolution.trim(),
        json!({ "continued": continued, "synced": synced.is_ok(), "resolutionPushed": pushed.trim() == resolution.trim() }),
    );

    j.step("the user's `git am` stops on a patch when the app syncs");
    std::fs::write(&plan, "# plan\n\na patch's line\n").expect("edit the plan");
    commit(&sandbox, &thoughts, "a patch");
    let patch = sandbox.root.join("plan.patch");
    let made = sandbox.git(&thoughts, &["format-patch", "-1", "--stdout"]);
    std::fs::write(&patch, format!("{made}\n")).expect("write the patch");
    sandbox.git(&thoughts, &["reset", "--quiet", "--hard", "HEAD~1"]);
    std::fs::write(&plan, "# plan\n\nmy own line\n").expect("edit the plan");
    commit(&sandbox, &thoughts, "my own line");
    let stopped = !git_may_fail(&sandbox, &thoughts, &["am", &patch.to_string_lossy()]);
    let said = remedy(&client, &project).await;
    let named = said
        .as_deref()
        .is_some_and(|said| said.contains("git am --abort"));
    let aborted = git_may_fail(&sandbox, &thoughts, &["am", "--abort"]);
    let synced = sync(&client, &project).await;
    j.guard(
        "a sync refuses a stopped `git am` with its own remedy, and syncs once the user aborts it",
        stopped && named && aborted && synced.is_ok(),
        json!({ "amStopped": stopped, "remedyNamesAm": named, "aborted": aborted, "synced": synced.is_ok() }),
    );

    j.step("behind a gitfile, the user has a merge open when the app syncs");
    let git_dir = behind_gitfile(&sandbox, &thoughts);
    sandbox.git(&thoughts, &["checkout", "--quiet", "-b", "side"]);
    std::fs::write(shared.join("aside.md"), "an aside\n").expect("write an aside");
    commit(&sandbox, &thoughts, "an aside");
    sandbox.git(&thoughts, &["checkout", "--quiet", "main"]);
    sandbox.git(
        &thoughts,
        &["merge", "--quiet", "--no-ff", "--no-commit", "side"],
    );
    let merging = git_dir.join("MERGE_HEAD").exists();
    let before = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    let refused = sync(&client, &project).await;
    let after = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    let still_merging = git_dir.join("MERGE_HEAD").exists();
    sandbox.git(&thoughts, &["merge", "--abort"]);
    sandbox.git(&thoughts, &["branch", "--quiet", "-D", "side"]);
    j.guard(
        "behind a gitfile, a sync refuses a merge the user has open and leaves it as it was",
        merging && unsettled(&refused) && before == after && still_merging,
        json!({ "merging": merging, "refused": unsettled(&refused), "untouched": before == after && still_merging }),
    );

    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "the server stops");
    j.finish();
}

// windows: the cut kills the sync's whole process group from a git hook with `ps` and `kill`, which
// Git for Windows' shell cannot aim at native processes
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_refuses_cut_rebase() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("sync_refuses_cut_rebase", &sandbox);
    let Shared {
        server,
        client,
        project,
        shared,
        thoughts,
        remote,
        mate,
    } = shared_with_teammate(&mut j, &sandbox, "# plan\n").await;
    let git_dir = behind_gitfile(&sandbox, &thoughts);
    let (sandbox, client, project) = (&sandbox, &client, project.as_str());
    let (thoughts, git_dir, remote, mate) = (&thoughts, &git_dir, &remote, &mate);
    let flag = sandbox.root.join("cut-once");
    let hooks = sandbox.root.join("cut-hooks");
    std::fs::create_dir_all(&hooks).expect("create the hooks dir");
    let rebase = git_dir.join("rebase-merge");
    let apply = git_dir.join("rebase-apply");
    sandbox.write_script(
        &hooks.join("reference-transaction"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = committed ] && [ -f '{flag}' ] || exit 0\nn=0\n[ -f '{rebase}/done' ] && n=$(wc -l < '{rebase}/done')\n[ -f '{apply}/next' ] && n=$(( $(cat '{apply}/next') - 1 ))\n[ \"$n\" -ge 2 ] || exit 0\nrm -f '{flag}'\nkill -9 -- -$(ps -o pgid= -p $$ | tr -d ' ')\n",
            flag = flag.display(),
            rebase = rebase.display(),
            apply = apply.display(),
        ),
    );
    sandbox.git(
        thoughts,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    );
    let notes = thoughts.join("cut-notes");
    std::fs::create_dir_all(&notes).expect("create a dir");
    let mut round = 0;
    let mut cut = |label: &str| {
        round += 1;
        let note = mate.join(format!("mate-{round}.md"));
        sandbox.git(mate, &["pull", "--quiet", "--rebase", "origin", "main"]);
        std::fs::write(&note, "a teammate's note\n").expect("write a note");
        commit(sandbox, mate, label);
        sandbox.git(mate, &["push", "--quiet", "origin", "HEAD:main"]);
        (0..5).for_each(|i| {
            std::fs::write(
                notes.join(format!("r{round}-{i}.md")),
                format!("note {i}\n"),
            )
            .expect("write a note");
            std::fs::write(notes.join("log.md"), format!("round {round}, note {i}\n"))
                .expect("rewrite the log");
            commit(sandbox, thoughts, &format!("note {round}-{i}"));
        });
        std::fs::write(&flag, "").expect("arm the cut");
        format!("mate-{round}.md")
    };
    let all_pushed = |names: &[String]| {
        let tree = sandbox.git(remote, &["ls-tree", "-r", "--name-only", "main"]);
        names
            .iter()
            .all(|name| tree.lines().any(|path| path.ends_with(name.as_str())))
    };

    let user_hooks = sandbox.root.join("user-hooks");
    std::fs::create_dir_all(&user_hooks).expect("create the user's hooks dir");
    let no_hooks = format!("core.hooksPath={}", user_hooks.to_string_lossy());
    let follow = |said: &Option<String>| {
        said.as_deref().is_some_and(|said| {
            let commands: Vec<&str> = said.split('`').skip(1).step_by(2).collect();
            !commands.is_empty()
                && commands.iter().all(|command| {
                    command.strip_prefix("git ").is_some_and(|args| {
                        let args: Vec<&str> = ["-c", &no_hooks]
                            .into_iter()
                            .chain(args.split(' '))
                            .collect();
                        git_may_fail(sandbox, thoughts, &args)
                    })
                })
        })
    };
    let pushed_body = |path: &str, body: &str| {
        sandbox
            .git(remote, &["show", &format!("main:{path}")])
            .contains(body)
    };

    j.step("a sync is cut mid-rebase, and the user edits notes git is told to ignore before the next one");
    let mate_note = cut("cut one");
    let first = sync(client, project).await;
    let _ = std::fs::remove_file(&flag);
    let left = rebase.exists();
    let plan = shared.join("plan.md");
    let plan_path = sandbox.git(thoughts, &["ls-files", "--full-name", "*plan.md"]);
    let seed_path = sandbox.git(thoughts, &["ls-files", "--full-name", "*seed*"]);
    sandbox.git(
        thoughts,
        &["update-index", "--assume-unchanged", &plan_path],
    );
    sandbox.git(thoughts, &["update-index", "--skip-worktree", &seed_path]);
    std::fs::write(&plan, "# plan\nmy reply\n").expect("edit the plan");
    std::fs::write(thoughts.join(&seed_path), "# seed\nmy aside\n").expect("edit the seed");
    std::fs::write(thoughts.join("fresh.md"), "a new note\n").expect("write a new note");
    let said = remedy(client, project).await;
    let followed = follow(&said);
    let synced = sync(client, project).await;
    let notes: Vec<String> = std::iter::once(mate_note)
        .chain(["fresh.md".to_string()])
        .chain((0..5).map(|i| format!("r1-{i}.md")))
        .collect();
    let kept = pushed_body(&plan_path, "my reply") && pushed_body(&seed_path, "my aside");
    j.guard(
        "following the refusal as printed syncs every note and both hidden edits",
        first.is_err() && left && followed && synced.is_ok() && kept && all_pushed(&notes),
        json!({ "cut": first.is_err() && left, "followed": followed, "synced": synced.is_ok(), "hiddenEditsPushed": kept, "allPushed": all_pushed(&notes) }),
    );

    j.step("a sync is cut mid-rebase, and a note is committed on its detached HEAD");
    let mate_note = cut("cut two");
    let first = sync(client, project).await;
    let _ = std::fs::remove_file(&flag);
    let left = rebase.exists();
    std::fs::write(thoughts.join("kept.md"), "a note committed after the cut\n")
        .expect("write a note");
    commit(sandbox, thoughts, "a note after the cut");
    let said = remedy(client, project).await;
    let followed = follow(&said);
    let synced = sync(client, project).await;
    let notes: Vec<String> = [mate_note, "kept.md".to_string()]
        .into_iter()
        .chain((0..5).map(|i| format!("r2-{i}.md")))
        .collect();
    j.guard(
        "following the refusal as printed syncs the commit with every note",
        first.is_err() && left && followed && synced.is_ok() && all_pushed(&notes),
        json!({ "cut": first.is_err() && left, "followed": followed, "synced": synced.is_ok(), "allPushed": all_pushed(&notes) }),
    );

    j.step("a sync is cut mid-rebase in a clean tree, with an older stash the user keeps");
    std::fs::write(thoughts.join("experiment.md"), "an old experiment\n").expect("write a note");
    sandbox.git(
        thoughts,
        &["stash", "push", "--quiet", "-u", "-m", "old experiment"],
    );
    let mate_note = cut("cut three");
    let first = sync(client, project).await;
    let _ = std::fs::remove_file(&flag);
    let left = rebase.exists();
    let said = remedy(client, project).await;
    let waits = said
        .as_deref()
        .is_some_and(|said| said.starts_with("If a sync may still be running"));
    let followed = follow(&said);
    let synced = sync(client, project).await;
    let stash_kept = sandbox
        .git(thoughts, &["stash", "list"])
        .contains("old experiment")
        && !thoughts.join("experiment.md").exists();
    let notes: Vec<String> = std::iter::once(mate_note)
        .chain((0..5).map(|i| format!("r3-{i}.md")))
        .collect();
    j.guard(
        "following the refusal as printed syncs every note and leaves the older stash alone",
        first.is_err() && left && waits && followed && synced.is_ok() && stash_kept && all_pushed(&notes),
        json!({ "cut": first.is_err() && left, "followed": waits && followed, "synced": synced.is_ok(), "stashKept": stash_kept, "allPushed": all_pushed(&notes) }),
    );

    j.step("with git's apply backend and a second branch at its tip, a sync is cut before git records its branch");
    sandbox.git(thoughts, &["config", "rebase.backend", "apply"]);
    let mate_note = cut("cut four");
    sandbox.git(thoughts, &["-c", &no_hooks, "branch", "aside"]);
    let first = sync(client, project).await;
    let _ = std::fs::remove_file(&flag);
    let left = apply.exists() && !apply.join("head-name").exists();
    std::fs::write(
        thoughts.join("later.md"),
        "a note committed after the cut\n",
    )
    .expect("write a note");
    commit(sandbox, thoughts, "a note after the cut");
    let said = remedy(client, project).await;
    let followed = follow(&said);
    sandbox.git(thoughts, &["config", "--unset", "rebase.backend"]);
    let synced = sync(client, project).await;
    let on_main = std::fs::read_to_string(git_dir.join("HEAD"))
        .is_ok_and(|head| head.trim() == "ref: refs/heads/main");
    let notes: Vec<String> = [mate_note, "later.md".to_string()]
        .into_iter()
        .chain((0..5).map(|i| format!("r4-{i}.md")))
        .collect();
    j.guard(
        "following the refusal as printed returns to main and syncs the commit with every note",
        first.is_err() && left && followed && synced.is_ok() && on_main && all_pushed(&notes),
        json!({ "cut": first.is_err() && left, "followed": followed, "synced": synced.is_ok(), "onMain": on_main, "allPushed": all_pushed(&notes) }),
    );
    let stopped = server.shutdown(client).await;
    assert!(stopped.status.success(), "the server stops");
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_spares_user_rebase() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("sync_spares_user_rebase", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let syncing = sync_to_hung_remote(&mut j, &sandbox, &server, &client, project.clone()).await;
    let shared = syncing.shared.clone();

    j.step("the server stops while that sync waits on the remote");
    let stopped = server.shutdown(&client).await;
    let ended = tokio::task::spawn_blocking(move || syncing.all_closed())
        .await
        .expect("watch the remote");
    j.guard(
        "the server exits and ends the sync",
        stopped.status.success() && ended,
        json!({ "exited": stopped.status.success(), "connectionsClosed": ended }),
    );

    j.step("the user amends a note in their own rebase and pauses it, and the next server syncs");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let thoughts = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--show-toplevel"]));
    let git_dir = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--absolute-git-dir"]));
    let mine = shared.join("mine");
    std::fs::create_dir_all(&mine).expect("create a dir");
    let picks: Vec<String> = (0..3)
        .map(|i| {
            std::fs::write(mine.join(format!("m{i}.md")), format!("mine {i}\n"))
                .expect("write a note");
            commit(&sandbox, &thoughts, &format!("mine {i}"));
            sandbox.git(&thoughts, &["rev-parse", "HEAD"])
        })
        .collect();
    let todo = sandbox.root.join("todo");
    std::fs::write(
        &todo,
        format!(
            "edit {} mine 0\npick {} mine 1\nbreak\npick {} mine 2\n",
            picks[0], picks[1], picks[2]
        ),
    )
    .expect("write the todo");
    let editor = format!(
        "sequence.editor=cp '{}'",
        todo.to_string_lossy().replace('\\', "/")
    );
    let amended_note = mine.join("m0.md");
    let paused = git_may_fail(
        &sandbox,
        &thoughts,
        &["-c", &editor, "rebase", "-i", "HEAD~3"],
    ) && std::fs::write(&amended_note, "mine 0\namended\n").is_ok()
        && git_may_fail(&sandbox, &thoughts, &["add", "-A"])
        && git_may_fail(
            &sandbox,
            &thoughts,
            &["commit", "--quiet", "--amend", "--no-edit"],
        )
        && git_may_fail(
            &sandbox,
            &thoughts,
            &["-c", "core.editor=true", "rebase", "--continue"],
        );
    let rebase = git_dir.join("rebase-merge");
    let at_break = rebase.exists() && !rebase.join("stopped-sha").exists();
    let refused = sync(&client, &project).await;
    let kept = rebase.exists()
        && std::fs::read_to_string(&amended_note).is_ok_and(|body| body.contains("amended"));
    j.guard(
        "a sync refuses the user's paused rebase and keeps their amended note",
        paused && at_break && unsettled(&refused) && kept,
        json!({ "paused": paused && at_break, "refused": unsettled(&refused), "amendKept": kept }),
    );

    j.step("the user finishes their rebase, and the app syncs it");
    let continued = git_may_fail(&sandbox, &thoughts, &["rebase", "--continue"]);
    let remote = bare_remote(&sandbox);
    sandbox.git(
        &shared,
        &["remote", "set-url", "origin", &remote.to_string_lossy()],
    );
    let synced = sync(&client, &project).await;
    let path = sandbox.git(&thoughts, &["ls-files", "--full-name", "*m0.md"]);
    let pushed = sandbox
        .git(&remote, &["show", &format!("main:{path}")])
        .contains("amended");
    j.guard(
        "the sync pushes the amended note",
        continued && synced.is_ok() && pushed,
        json!({ "continued": continued, "synced": synced.is_ok(), "amendPushed": pushed }),
    );
    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "the second server stops");
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_two_installs() {
    let mut sandbox = Sandbox::new();
    let mut j = Journey::new("sync_two_installs", &sandbox);
    let Shared {
        server,
        client,
        project,
        shared,
        thoughts,
        remote,
        mate,
    } = shared_with_teammate(&mut j, &sandbox, "# plan\n").await;
    let git_dir = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--absolute-git-dir"]));

    j.step("install A's sync must rebase local notes onto a teammate's");
    std::fs::write(mate.join("teammate.md"), "# a teammate's note\n").expect("write a note");
    commit(&sandbox, &mate, "teammate");
    sandbox.git(&mate, &["push", "--quiet", "origin", "HEAD:main"]);
    let notes = shared.join("local");
    std::fs::create_dir_all(&notes).expect("create a dir");
    (0..LOCAL_NOTES).for_each(|i| {
        std::fs::write(notes.join(format!("n{i}.md")), format!("note {i}\n"))
            .expect("write a note");
        commit(&sandbox, &thoughts, &format!("note {i}"));
    });
    let hooks = sandbox.root.join("thoughts-hooks");
    std::fs::create_dir_all(&hooks).expect("create the hooks dir");
    sandbox.write_script(&hooks.join("reference-transaction"), SLOW_REBASE_HOOK);
    sandbox.git(
        &thoughts,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    );
    let syncing = server.client();
    let call = project.clone();
    let first = tokio::spawn(async move { sync(&syncing, &call).await });
    let rebase = git_dir.join("rebase-merge");
    let waited = Instant::now();
    while !rebase.exists() && waited.elapsed() < REACHED {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    j.step("install B, with its own data dirs and the same thoughts repo, syncs while A rebases");
    let own = (
        sandbox.app_data.clone(),
        sandbox.app_config.clone(),
        sandbox.logs.clone(),
    );
    let other = sandbox.root.join("install-b");
    sandbox.app_data = other.join("data");
    sandbox.app_config = other.join("config");
    sandbox.logs = other.join("logs");
    [&sandbox.app_data, &sandbox.app_config, &sandbox.logs]
        .iter()
        .for_each(|dir| std::fs::create_dir_all(dir).expect("create a dir"));
    let server_b = Server::start(&sandbox).await;
    let client_b = server_b.client();
    let overlapped = rebase.exists();
    let second = sync(&client_b, &project).await;
    let first = first.await.expect("install A's sync");
    let on_branch =
        std::fs::read_to_string(git_dir.join("HEAD")).is_ok_and(|head| head.starts_with("ref: "));
    let pushed = sandbox
        .git(&remote, &["ls-tree", "-r", "--name-only", "main"])
        .lines()
        .filter(|path| path.contains("/local/n"))
        .count();
    j.guard(
        "B's sync waits for A's rebase, both succeed, and every note is on the branch and the remote",
        overlapped
            && first.is_ok()
            && second.is_ok()
            && on_branch
            && !rebase.exists()
            && pushed == LOCAL_NOTES,
        json!({ "overlapped": overlapped, "firstSynced": first.is_ok(), "secondSynced": second.is_ok(), "onBranch": on_branch, "allPushed": pushed == LOCAL_NOTES }),
    );
    let stopped = server_b.shutdown(&client_b).await;
    assert!(stopped.status.success(), "install B stops");
    (sandbox.app_data, sandbox.app_config, sandbox.logs) = own;
    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "install A stops");
    j.finish();
}
