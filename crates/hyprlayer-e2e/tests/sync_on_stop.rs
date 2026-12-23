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
// v0.10.0 and v0.11.0-rc.2.1), which a server must fit whatever desktop restarts it.
const RELEASED_GONE_POLLS: u32 = 10;
const RELEASED_GONE_DELAY: Duration = Duration::from_millis(100);
const RELEASED_SPAWNS: u32 = 5;
const RELEASED_SPAWN_DELAY: Duration = Duration::from_secs(1);
pub(crate) const RELEASED_LOCK_BUDGET: Duration = Duration::from_secs(4);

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

pub(crate) async fn socket_gone(socket: &Path) -> bool {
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
pub(crate) async fn lock_freed(lock: &Path) -> Option<Duration> {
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

pub(crate) async fn respawn(sandbox: &Sandbox) -> (Option<Server>, Vec<String>) {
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

async fn refusal(client: &RpcClient, project: &str) -> Option<String> {
    client
        .call(Request::SyncThoughts {
            path: project.to_string(),
            message: None,
        })
        .await
        .err()
        .filter(|e| e.code == "thoughts_unsettled")
        .map(|e| format!("{} {}", e.message, e.remedy.unwrap_or_default()))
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
    let refused = refusal(&client, &project).await;
    let after = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    j.guard(
        "a sync refuses a rebase the user is resolving, and leaves their resolution as it was",
        stopped && refused.as_deref().is_some_and(|said| !said.contains('`')) && before == after,
        json!({ "userStopped": stopped, "refused": refused.as_deref().is_some_and(|said| !said.contains('`')), "untouched": before == after }),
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
    let said = refusal(&client, &project).await;
    let named = said
        .as_deref()
        .is_some_and(|said| said.contains("git am") && !said.contains('`'));
    let aborted = git_may_fail(&sandbox, &thoughts, &["am", "--abort"]);
    let synced = sync(&client, &project).await;
    j.guard(
        "a sync refuses a stopped `git am` by name, printing no command, and syncs once the user aborts it",
        stopped && named && aborted && synced.is_ok(),
        json!({ "amStopped": stopped, "namesAmOnly": named, "aborted": aborted, "synced": synced.is_ok() }),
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
    let refused = refusal(&client, &project).await;
    let after = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    let still_merging = git_dir.join("MERGE_HEAD").exists();
    sandbox.git(&thoughts, &["merge", "--abort"]);
    sandbox.git(&thoughts, &["branch", "--quiet", "-D", "side"]);
    j.guard(
        "behind a gitfile, a sync refuses a merge the user has open and leaves it as it was",
        merging && refused.as_deref().is_some_and(|said| !said.contains('`')) && before == after && still_merging,
        json!({ "merging": merging, "refused": refused.as_deref().is_some_and(|said| !said.contains('`')), "untouched": before == after && still_merging }),
    );

    j.step("a stopped server's sync record now names a process that is not its sync");
    let running = git_dir.join("hyprlayer-sync.pid");
    let long_ago = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_secs()
        - 1000;
    let mut stranger = std::process::Command::new("git");
    stranger
        .args(["hash-object", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null());
    // windows: no process group to lead there, so the stranger only takes the recorded pid
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut stranger, 0);
    let mut stranger = stranger.spawn().expect("start an unrelated process");
    std::fs::write(&running, format!("{} {long_ago}", stranger.id()))
        .expect("record the reused pid");
    let reused = sync(&client, &project).await;
    let reused_cleared = !running.exists();
    stranger.kill().expect("end the unrelated process");
    let _ = stranger.wait();
    std::fs::write(&running, format!("0 {long_ago}")).expect("record a garbage pid");
    let garbage = sync(&client, &project).await;
    let garbage_cleared = !running.exists();
    j.guard(
        "a sync record whose pid now belongs to an unrelated process, or no pid at all, is dropped and the sync runs",
        reused.is_ok() && reused_cleared && garbage.is_ok() && garbage_cleared,
        json!({ "reusedSynced": reused.is_ok(), "reusedCleared": reused_cleared, "garbageSynced": garbage.is_ok(), "garbageCleared": garbage_cleared }),
    );

    j.step("behind a gitfile, git left its index lock when the app syncs");
    let lock = git_dir.join("index.lock");
    std::fs::write(&lock, "").expect("leave an index lock");
    std::fs::write(&running, format!("0 {long_ago}")).expect("record a garbage pid");
    let before = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    let said = refusal(&client, &project).await;
    let after = snapshot(&sandbox, &thoughts, &git_dir, &plan);
    let stale_cleared = !running.exists();
    let named = said.as_deref().is_some_and(|said| {
        said.contains("thoughts-git") && said.contains("index.lock") && !said.contains('`')
    });
    std::fs::remove_file(&lock).expect("delete the index lock");
    let synced = sync(&client, &project).await;
    j.guard(
        "a sync refuses a left index lock by its path, printing no command, and syncs once the user deletes it",
        named && before == after && synced.is_ok() && stale_cleared,
        json!({ "namesLock": named, "untouched": before == after, "synced": synced.is_ok(), "staleRecordCleared": stale_cleared }),
    );

    j.step("in a git dir named with an apostrophe, a git takes the index lock while the CLI pulls");
    let quoted = sandbox.root.join("it's thoughts-git");
    std::fs::rename(&git_dir, &quoted).expect("rename the git dir");
    std::fs::write(
        thoughts.join(".git"),
        format!("gitdir: {}\n", quoted.to_string_lossy().replace('\\', "/")),
    )
    .expect("point the gitfile at it");
    let lock = quoted.join("index.lock");
    let hooks = sandbox.root.join("lock-hooks");
    std::fs::create_dir_all(&hooks).expect("create the hooks dir");
    sandbox.write_script(
        &hooks.join("pre-rebase"),
        &format!(
            "#!/bin/sh\n: > \"{}\"\n",
            lock.to_string_lossy().replace('\\', "/")
        ),
    );
    sandbox.git(
        &thoughts,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    );
    std::fs::write(shared.join("mine.md"), "my note\n").expect("write my note");
    teammate_push(&mate.join("theirs.md"), "their note\n", "their note");
    let remedy = client
        .call(Request::SyncThoughts {
            path: project.to_string(),
            message: None,
        })
        .await
        .err()
        .and_then(|e| e.remedy)
        .unwrap_or_default();
    let named = remedy
        .split_once("index lock at ")
        .and_then(|(_, rest)| rest.split_once(" in the thoughts repo"))
        .is_some_and(|(path, _)| {
            path.ends_with("it's thoughts-git/index.lock") && Path::new(path).exists()
        });
    sandbox.git(&thoughts, &["config", "--unset", "core.hooksPath"]);
    let _ = std::fs::remove_file(&lock);
    let synced = sync(&client, &project).await;
    j.guard(
        "a pull the lock stops names the whole lock path, apostrophe and all, and syncs once it is gone",
        named && synced.is_ok(),
        json!({ "namesWholePath": named, "synced": synced.is_ok() }),
    );

    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "the server stops");
    j.finish();
}

// windows: only the cut scenario, which kills from a git hook Git for Windows cannot aim, follows them
#[cfg(unix)]
struct Literal {
    ran: Vec<String>,
    synced: bool,
    held: bool,
}

// WHY: runs every backticked git command a refusal prints, as printed, until a sync succeeds or a
// refusal prints none; `held` is that last refusal leaving the repo as it found it.
// windows: only the cut scenario, which kills from a git hook Git for Windows cannot aim, follows them
#[cfg(unix)]
async fn follow_literally(
    sandbox: &Sandbox,
    client: &RpcClient,
    project: &str,
    thoughts: &Path,
    git_dir: &Path,
    no_hooks: &str,
    file: &Path,
) -> Literal {
    let mut ran = Vec::new();
    for _ in 0..3 {
        let before = snapshot(sandbox, thoughts, git_dir, file);
        let said = match client
            .call(Request::SyncThoughts {
                path: project.to_string(),
                message: None,
            })
            .await
        {
            Ok(_) => {
                return Literal {
                    ran,
                    synced: true,
                    held: false,
                };
            }
            Err(e) if e.code == "thoughts_unsettled" => e.remedy.unwrap_or_default(),
            Err(_) => break,
        };
        let held = snapshot(sandbox, thoughts, git_dir, file) == before;
        let commands: Vec<String> = said
            .split('`')
            .skip(1)
            .step_by(2)
            .filter_map(|command| command.strip_prefix("git "))
            .map(str::to_string)
            .collect();
        if commands.is_empty() {
            return Literal {
                ran,
                synced: false,
                held,
            };
        }
        for command in commands {
            let args: Vec<&str> = ["-c", no_hooks]
                .into_iter()
                .chain(command.split(' '))
                .collect();
            let ok = git_may_fail(sandbox, thoughts, &args);
            ran.push(command);
            if !ok {
                return Literal {
                    ran,
                    synced: false,
                    held: false,
                };
            }
        }
    }
    Literal {
        ran,
        synced: false,
        held: false,
    }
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
    let flag = sandbox.root.join("cut-at");
    let hooks = sandbox.root.join("cut-hooks");
    std::fs::create_dir_all(&hooks).expect("create the hooks dir");
    let rebase = git_dir.join("rebase-merge");
    let apply = git_dir.join("rebase-apply");
    sandbox.write_script(
        &hooks.join("reference-transaction"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = committed ] && [ -f '{flag}' ] || exit 0\nn=0\n[ -f '{rebase}/done' ] && n=$(wc -l < '{rebase}/done')\n[ -f '{apply}/next' ] && n=$(( $(cat '{apply}/next') - 1 ))\n[ \"$n\" -ge \"$(cat '{flag}')\" ] || exit 0\nrm -f '{flag}'\nkill -9 -- -$(ps -o pgid= -p $$ | tr -d ' ')\n",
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
    let mut cut = |label: &str, count: usize, at: usize| {
        round += 1;
        let note = mate.join(format!("mate-{round}.md"));
        sandbox.git(mate, &["pull", "--quiet", "--rebase", "origin", "main"]);
        std::fs::write(&note, "a teammate's note\n").expect("write a note");
        commit(sandbox, mate, label);
        sandbox.git(mate, &["push", "--quiet", "origin", "HEAD:main"]);
        (0..count).for_each(|i| {
            std::fs::write(
                notes.join(format!("r{round}-{i}.md")),
                format!("note {i}\n"),
            )
            .expect("write a note");
            std::fs::write(notes.join("log.md"), format!("round {round}, note {i}\n"))
                .expect("rewrite the log");
            commit(sandbox, thoughts, &format!("note {round}-{i}"));
        });
        std::fs::write(&flag, at.to_string()).expect("arm the cut");
        std::iter::once(format!("mate-{round}.md"))
            .chain((0..count).map(move |i| format!("r{round}-{i}.md")))
            .collect::<Vec<String>>()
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
    let user = |args: &[&str]| {
        let args: Vec<&str> = ["-c", no_hooks.as_str()]
            .iter()
            .chain(args)
            .copied()
            .collect();
        git_may_fail(sandbox, thoughts, &args)
    };
    let pushed_body = |path: &str, body: &str| {
        sandbox
            .git(remote, &["show", &format!("main:{path}")])
            .contains(body)
    };
    let plan = shared.join("plan.md");
    let literally = || {
        follow_literally(
            sandbox, client, project, thoughts, git_dir, &no_hooks, &plan,
        )
    };
    let cut_sync = || async {
        let first = sync(client, project).await;
        let _ = std::fs::remove_file(&flag);
        first.is_err()
    };
    let outcome = |lit: &Literal, recovered: bool, pushed: bool| {
        let lost_nothing = lit.ran.is_empty() && lit.held && recovered && pushed;
        (
            lost_nothing,
            json!({ "ran": lit.ran, "synced": lit.synced, "refusedUntouched": lit.held, "recovered": recovered, "allPushed": pushed }),
        )
    };

    j.step("a sync is cut mid-rebase, and the user edits notes git is told to ignore before the next one");
    let mut names = cut("cut one", 5, 2);
    let cut_left = cut_sync().await && rebase.exists();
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
    names.push("fresh.md".into());
    let lit = literally().await;
    let recovered = lit.synced
        || (user(&["update-index", "--no-assume-unchanged", &plan_path])
            && user(&["update-index", "--no-skip-worktree", &seed_path])
            && user(&["stash", "push", "--quiet", "-u", "-m", "round one"])
            && user(&["rebase", "--abort"])
            && user(&["stash", "pop", "--quiet"])
            && sync(client, project).await.is_ok());
    let pushed = all_pushed(&names)
        && pushed_body(&plan_path, "my reply")
        && pushed_body(&seed_path, "my aside");
    let (ok, evidence) = outcome(&lit, recovered, pushed);
    j.guard(
        "the refusal prints no command and leaves the repo as it was, and the user's own recovery loses neither a note nor a hidden edit",
        cut_left && ok,
        json!({ "cut": cut_left, "after": evidence }),
    );

    j.step("a sync is cut mid-rebase, and a note is committed on its detached HEAD");
    let mut names = cut("cut two", 5, 2);
    let cut_left = cut_sync().await && rebase.exists();
    std::fs::write(thoughts.join("kept.md"), "a note committed after the cut\n")
        .expect("write a note");
    commit(sandbox, thoughts, "a note after the cut");
    names.push("kept.md".into());
    let after_cut = sandbox.git(thoughts, &["rev-parse", "HEAD"]);
    let lit = literally().await;
    let recovered = lit.synced
        || (user(&["rebase", "--abort"])
            && user(&["cherry-pick", &after_cut])
            && sync(client, project).await.is_ok());
    let (ok, evidence) = outcome(&lit, recovered, all_pushed(&names));
    j.guard(
        "the refusal prints no command and leaves the repo as it was, and the user's own recovery loses neither a note nor the commit",
        cut_left && ok,
        json!({ "cut": cut_left, "after": evidence }),
    );

    j.step("a sync is cut mid-rebase in a clean tree, with an older stash the user keeps");
    std::fs::write(thoughts.join("experiment.md"), "an old experiment\n").expect("write a note");
    sandbox.git(
        thoughts,
        &["stash", "push", "--quiet", "-u", "-m", "old experiment"],
    );
    let names = cut("cut three", 5, 2);
    let cut_left = cut_sync().await && rebase.exists();
    let lit = literally().await;
    let recovered =
        lit.synced || (user(&["rebase", "--abort"]) && sync(client, project).await.is_ok());
    let stash_kept = sandbox
        .git(thoughts, &["stash", "list"])
        .contains("old experiment")
        && !thoughts.join("experiment.md").exists();
    let (ok, evidence) = outcome(&lit, recovered, all_pushed(&names));
    j.guard(
        "the refusal prints no command and leaves the repo as it was, and the user's own recovery loses no note and leave the older stash alone",
        cut_left && ok && stash_kept,
        json!({ "cut": cut_left, "after": evidence, "stashKept": stash_kept }),
    );

    j.step("a sync is cut after 60 picks of a rebase of 70 notes");
    let names = cut("cut four", 70, 60);
    let cut_left = cut_sync().await && rebase.exists();
    let lit = literally().await;
    let recovered =
        lit.synced || (user(&["rebase", "--abort"]) && sync(client, project).await.is_ok());
    let (ok, evidence) = outcome(&lit, recovered, all_pushed(&names));
    j.guard(
        "past 50 picks the refusal prints no command and leaves the repo as it was, and the user's own recovery loses no note",
        cut_left && ok,
        json!({ "cut": cut_left, "after": evidence }),
    );

    j.step("with git's apply backend, a sync is cut before git records its branch");
    sandbox.git(thoughts, &["config", "rebase.backend", "apply"]);
    let names = cut("cut five", 5, 2);
    let cut_left = cut_sync().await && apply.exists() && !apply.join("head-name").exists();
    let lit = literally().await;
    let recovered = lit.synced
        || ((!apply.exists() || user(&["am", "--abort"]))
            && user(&["checkout", "--quiet", "main"])
            && sync(client, project).await.is_ok());
    let (ok, evidence) = outcome(&lit, recovered, all_pushed(&names));
    j.guard(
        "the apply backend's refusal prints no command, and the user's own recovery loses no note",
        cut_left && ok,
        json!({ "cut": cut_left, "after": evidence }),
    );

    j.step("with git's apply backend and a second branch at its tip, a note is committed after the cut");
    let mut names = cut("cut six", 5, 2);
    sandbox.git(thoughts, &["-c", &no_hooks, "branch", "aside"]);
    let cut_left = cut_sync().await && apply.exists() && !apply.join("head-name").exists();
    std::fs::write(
        thoughts.join("later.md"),
        "a note committed after the cut\n",
    )
    .expect("write a note");
    commit(sandbox, thoughts, "a note after the cut");
    names.push("later.md".into());
    let after_cut = sandbox.git(thoughts, &["rev-parse", "HEAD"]);
    let lit = literally().await;
    let recovered = lit.synced
        || (user(&["am", "--abort"])
            && user(&["checkout", "--quiet", "main"])
            && user(&["cherry-pick", &after_cut])
            && sync(client, project).await.is_ok());
    let on_main = std::fs::read_to_string(git_dir.join("HEAD"))
        .is_ok_and(|head| head.trim() == "ref: refs/heads/main");
    let (ok, evidence) = outcome(&lit, recovered, all_pushed(&names));
    j.guard(
        "the apply backend's refusal prints no command, and the user's own recovery loses neither a note nor the commit and pushes no other branch",
        cut_left && ok && on_main && !sandbox.git(remote, &["branch", "--list", "aside"]).contains("aside"),
        json!({ "cut": cut_left, "after": evidence, "onMain": on_main }),
    );
    sandbox.git(thoughts, &["config", "--unset", "rebase.backend"]);

    j.step("a sync is cut mid-rebase, then the user commits a note and merges a teammate's in with a plain pull");
    let mut names = cut("cut seven", 5, 2);
    let cut_left = cut_sync().await && rebase.exists();
    std::fs::write(
        thoughts.join("merged.md"),
        "a note committed before the merge\n",
    )
    .expect("write a note");
    commit(sandbox, thoughts, "a note before the merge");
    let after_cut = sandbox.git(thoughts, &["rev-parse", "HEAD"]);
    sandbox.git(mate, &["pull", "--quiet", "--rebase", "origin", "main"]);
    std::fs::write(mate.join("mate-merged.md"), "a teammate's note\n").expect("write a note");
    commit(sandbox, mate, "a teammate's note to merge");
    sandbox.git(mate, &["push", "--quiet", "origin", "HEAD:main"]);
    let merged = user(&[
        "pull",
        "--quiet",
        "--no-rebase",
        "--no-edit",
        "origin",
        "main",
    ]);
    names.extend(["merged.md".into(), "mate-merged.md".into()]);
    let lit = literally().await;
    let recovered = user(&["rebase", "--abort"])
        && user(&["cherry-pick", &after_cut])
        && sync(client, project).await.is_ok();
    let (ok, evidence) = outcome(&lit, recovered, all_pushed(&names));
    j.guard(
        "after a merge on the cut rebase, the refusal prints no command and leaves the repo as it was, and the user's own recovery loses no note",
        cut_left && merged && ok,
        json!({ "cut": cut_left, "merged": merged, "after": evidence }),
    );

    j.step(
        "the user's interactive pull stops at a failed exec after they commit a note at its break",
    );
    let script = sandbox.root.join("break-then-fail.sh");
    sandbox.write_script(
        &script,
        "#!/bin/sh\nawk 'NR==1{print;print \"break\";next} NR==2{print;print \"exec false\";next} {print}' \"$1\" > \"$1.t\" && mv \"$1.t\" \"$1\"\n",
    );
    let mut names = cut("pull eight", 3, 0);
    let _ = std::fs::remove_file(&flag);
    let editor = format!("sequence.editor={}", script.display());
    let at_break = user(&[
        "-c",
        "pull.rebase=interactive",
        "-c",
        &editor,
        "pull",
        "--quiet",
        "origin",
        "main",
    ]) && rebase.exists();
    std::fs::write(
        thoughts.join("at-break.md"),
        "a note committed at the break\n",
    )
    .expect("write a note");
    commit(sandbox, thoughts, "a note at the break");
    names.push("at-break.md".into());
    let exec_failed = !user(&["-c", "core.editor=true", "rebase", "--continue"]) && rebase.exists();
    let lit = literally().await;
    let recovered = user(&["-c", "core.editor=true", "rebase", "--continue"])
        && sync(client, project).await.is_ok();
    let (ok, evidence) = outcome(&lit, recovered, all_pushed(&names));
    j.guard(
        "a user's pull stopped at a failed exec is refused with no command and left as it was, and continuing it loses no note",
        at_break && exec_failed && ok,
        json!({ "stoppedAtExec": at_break && exec_failed, "after": evidence }),
    );

    j.step("the user resolves their pull's conflict with a commit, then their continue is killed between picks");
    let kill_flag = sandbox.root.join("user-kill");
    let kill_hooks = sandbox.root.join("user-kill-hooks");
    std::fs::create_dir_all(&kill_hooks).expect("create the kill hooks dir");
    sandbox.write_script(
        &kill_hooks.join("reference-transaction"),
        &format!(
            "#!/bin/sh\n[ \"$1\" = committed ] && [ -f '{flag}' ] || exit 0\ngrep -q ' HEAD$' || exit 0\n[ \"$(grep -cv '^#' '{rebase}/done')\" -ge 2 ] || exit 0\nrm -f '{flag}'\nkill -9 $PPID\n",
            flag = kill_flag.display(),
            rebase = rebase.display(),
        ),
    );
    sandbox.git(mate, &["pull", "--quiet", "--rebase", "origin", "main"]);
    std::fs::write(mate.join(&plan_path), "# plan\ntheirs\n").expect("edit the plan");
    commit(sandbox, mate, "the teammate's plan line");
    sandbox.git(mate, &["push", "--quiet", "origin", "HEAD:main"]);
    std::fs::write(&plan, "# plan\nmine\n").expect("edit the plan");
    commit(sandbox, thoughts, "my plan line");
    let notes_nine: Vec<String> = (0..2).map(|i| format!("r9-{i}.md")).collect();
    notes_nine.iter().for_each(|name| {
        std::fs::write(thoughts.join("cut-notes").join(name), "a note\n").expect("write a note");
        commit(sandbox, thoughts, name);
    });
    let last = sandbox.git(thoughts, &["rev-parse", "HEAD"]);
    let conflicted = !user(&["pull", "--quiet", "--rebase", "origin", "main"]) && rebase.exists();
    std::fs::write(&plan, "# plan\nresolved\n").expect("resolve the plan");
    std::fs::write(thoughts.join("resolution.md"), "written while resolving\n")
        .expect("write a note");
    let resolved = user(&["add", "-A"]) && user(&["commit", "--quiet", "-m", "my resolution"]);
    std::fs::write(&kill_flag, "").expect("arm the kill");
    let kill = format!("core.hooksPath={}", kill_hooks.display());
    let killed = !git_may_fail(
        sandbox,
        thoughts,
        &[
            "-c",
            &kill,
            "-c",
            "core.editor=true",
            "rebase",
            "--continue",
        ],
    ) && rebase.exists();
    let names: Vec<String> = notes_nine
        .into_iter()
        .chain(["resolution.md".into()])
        .collect();
    let lit = literally().await;
    let recovered = user(&["rebase", "--quit"])
        && user(&["checkout", "--quiet", "-B", "main"])
        && user(&["cherry-pick", &last])
        && sync(client, project).await.is_ok();
    let pushed = all_pushed(&names) && pushed_body(&plan_path, "resolved");
    let (ok, evidence) = outcome(&lit, recovered, pushed);
    j.guard(
        "a user's continue killed after their resolution commit is refused with no command and left as it was, and their own recovery loses no note",
        conflicted && resolved && killed && ok,
        json!({ "killedAfterResolution": conflicted && resolved && killed, "after": evidence }),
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

// windows: a stopped sync is watched by its CLI's pid alone there, with no session to outlive it
#[cfg(unix)]
fn in_new_session(cwd: &Path, script: &str) -> (u32, u64, Vec<u32>) {
    use std::os::unix::process::CommandExt;
    let mut leader = std::process::Command::new("sh");
    leader
        .args(["-c", script])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches only the child.
    unsafe {
        leader.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after the epoch")
        .as_secs();
    let child = leader
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("start the session leader");
    let pid = child.id();
    let out = child.wait_with_output().expect("the leader ends");
    let members = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| line.trim().parse().expect("a member's pid"))
        .collect();
    (pid, start, members)
}

// windows: the left daemon and the waited git need a session of their own, which Windows lacks
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_skips_left_git_daemon() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("sync_skips_left_git_daemon", &sandbox);
    let Shared {
        server,
        client,
        project,
        thoughts,
        ..
    } = shared_with_teammate(&mut j, &sandbox, "# plan\n\nline one\n").await;
    let git_dir = PathBuf::from(sandbox.git(&thoughts, &["rev-parse", "--absolute-git-dir"]));
    let running = git_dir.join("hyprlayer-sync.pid");
    let alive = |pid: u32| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|status| status.success())
    };
    let end = |pid: u32| {
        let _ = std::process::Command::new("kill")
            .arg(pid.to_string())
            .status();
    };

    j.step("a stopped sync's session holds only the credential cache daemon its git started");
    let cache = sandbox.root.join("cred-cache");
    std::fs::create_dir_all(&cache).expect("make the cache dir");
    std::fs::set_permissions(&cache, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("git wants the cache dir private");
    let (leader, start, members) = in_new_session(
        &thoughts,
        &format!(
            "git credential-cache--daemon '{}' </dev/null >/dev/null 2>&1 & echo $!",
            cache.join("sock").display()
        ),
    );
    let daemon = members[0];
    std::fs::write(&running, format!("{leader} {start}")).expect("record the stopped sync");
    let lingered = alive(daemon);
    let begun = Instant::now();
    // WHY: an idle credential cache daemon exits on its own after 30 s.
    let synced = tokio::time::timeout(Duration::from_secs(20), sync(&client, &project)).await;
    let prompt = begun.elapsed() < Duration::from_secs(10);
    let cleared = !running.exists();
    end(daemon);
    j.guard(
        "a git helper daemon left in the stopped sync's session does not hold the next sync",
        lingered && synced.as_ref().is_ok_and(|s| s.is_ok()) && prompt && cleared,
        json!({ "daemonLingered": lingered, "synced": synced.as_ref().is_ok_and(|s| s.is_ok()), "prompt": prompt, "recordCleared": cleared }),
    );

    let hold = sandbox.root.join("hold");
    let held_git = |args: &str| {
        format!(
            "mkfifo '{hold}' 2>/dev/null; exec 3<>'{hold}'; git {args} <&3 >/dev/null 2>&1 & echo $!",
            hold = hold.display()
        )
    };
    // WHY: macOS kills a copy of a system binary such as sleep, so the stand-ins are copies of git.
    let exec_git = PathBuf::from(sandbox.git(&sandbox.root, &["--exec-path"])).join("git");
    let copy_named = |name: &str| {
        let copy = sandbox.root.join(name);
        std::fs::copy(&exec_git, &copy).expect("copy git under another name");
        copy
    };

    j.step("a stopped sync's session holds a git working outside the thoughts repo and a git-named helper");
    let helper = copy_named("gitstatusd");
    let (leader, start, members) = in_new_session(
        &sandbox.root,
        &format!(
            "{}; (cd '{}' && exec '{}' hash-object --stdin <&3 >/dev/null 2>&1) & echo $!",
            held_git("hash-object --stdin"),
            thoughts.display(),
            helper.display()
        ),
    );
    std::fs::write(&running, format!("{leader} {start}")).expect("record the stopped sync");
    let lingered = members.iter().all(|pid| alive(*pid));
    let begun = Instant::now();
    let synced = tokio::time::timeout(Duration::from_secs(20), sync(&client, &project)).await;
    let prompt = begun.elapsed() < Duration::from_secs(10);
    let cleared = !running.exists();
    members.iter().for_each(|pid| end(*pid));
    // WHY: a sync this timeout gave up on still runs in the server, and would overlap the next step.
    if synced.is_err() {
        let _ = sync(&client, &project).await;
    }
    j.guard(
        "only a git or hyprlayer process working in the thoughts repo holds the next sync",
        lingered && synced.as_ref().is_ok_and(|s| s.is_ok()) && prompt && cleared,
        json!({ "lingered": lingered, "synced": synced.as_ref().is_ok_and(|s| s.is_ok()), "prompt": prompt, "recordCleared": cleared }),
    );

    j.step("a stopped sync's session still has a git working in the thoughts repo on a path ending in --daemon");
    let (leader, start, members) = in_new_session(
        &thoughts,
        &held_git("hash-object --stdin --path=notes--daemon"),
    );
    let worker = members[0];
    std::fs::write(&running, format!("{leader} {start}")).expect("record the stopped sync");
    let begun = Instant::now();
    let ((synced, took), _) = tokio::join!(
        async { (sync(&client, &project).await, begun.elapsed()) },
        async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            end(worker);
        }
    );
    let waited = took >= Duration::from_secs(3);
    j.guard(
        "the next sync waits for that git, then syncs once it ends",
        synced.is_ok() && waited && !running.exists(),
        json!({ "synced": synced.is_ok(), "waited": waited, "recordCleared": !running.exists() }),
    );

    j.step("a git and a hyprlayer process outlive a stopped sync for its whole run");
    let cli = copy_named("hyprlayer");
    let (leader, start, members) = in_new_session(
        &thoughts,
        &format!(
            "{}; '{}' hash-object --stdin <&3 >/dev/null 2>&1 & echo $!",
            held_git("hash-object --stdin"),
            cli.display()
        ),
    );
    let (git, hyprlayer) = (members[0], members[1]);
    // WHY: its members start within 360 s of the record, and the record is 360 s old once this sleep ends.
    std::fs::write(&running, format!("{leader} {}", start - 357)).expect("record the stopped sync");
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let said = client
        .call(Request::SyncThoughts {
            path: project.to_string(),
            message: None,
        })
        .await
        .err()
        .filter(|e| e.code == "thoughts_unsettled")
        .map(|e| format!("{} {}", e.message, e.remedy.unwrap_or_default()));
    let both = format!("git process {git} and hyprlayer process {hyprlayer}");
    let named = said.as_deref().is_some_and(|said| {
        said.contains(&format!("by {both},"))
            && said.contains(&format!("If {both} are hung, end them"))
    });
    end(git);
    end(hyprlayer);
    let _ = std::fs::remove_file(&running);
    let synced = sync(&client, &project).await;
    j.guard(
        "the refusal names each outliving process by what it is",
        named && synced.is_ok(),
        json!({ "namesEach": named, "syncedAfter": synced.is_ok() }),
    );
    let _ = std::fs::remove_file(&hold);

    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "the server stops");
    j.finish();
}
