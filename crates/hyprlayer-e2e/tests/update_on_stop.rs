use std::path::PathBuf;
use std::time::{Duration, Instant};

use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};

// WHY: enough files that the merge is still writing its index when the stop arrives.
const FILES: usize = 8000;
const MERGING: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_on_stop() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("update_on_stop", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "Merge work").await;
    let id = text(&view, "/item/id");
    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));

    j.step("a stop arrives while updating from the base writes the worktree's index");
    (0..FILES).for_each(|i| {
        let dir = repo.join("big").join((i / 1000).to_string());
        std::fs::create_dir_all(&dir).expect("create a dir");
        std::fs::write(dir.join(format!("f{i}.txt")), format!("{i}\n")).expect("write a file");
    });
    sandbox.git(&repo, &["add", "big"]);
    sandbox.git(&repo, &["commit", "--quiet", "--message", "big"]);
    let lock = PathBuf::from(sandbox.git(&worktree, &["rev-parse", "--absolute-git-dir"]))
        .join("index.lock");
    let updating = server.client();
    let update = id.clone();
    tokio::spawn(async move {
        let _ = updating
            .call(Request::UpdateWorkstreamFromBase { id: update })
            .await;
    });
    let started = Instant::now();
    while !lock.exists() && started.elapsed() < MERGING {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let merging = lock.exists();
    let stopped = server.shutdown(&client).await;
    let left = lock.exists();
    j.guard(
        "the server stops mid-merge and leaves no index.lock",
        merging && stopped.status.success() && !left,
        json!({ "merging": merging, "exited": stopped.status.success(), "lockLeft": left }),
    );

    j.step("the next server updates the workstream from its base");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let again = client
        .call(Request::UpdateWorkstreamFromBase { id })
        .await
        .map(|_| ())
        .map_err(|e| e.message);
    let files = walkdir_count(&worktree.join("big"));
    j.guard(
        "the update succeeds with every base file in the worktree",
        again.is_ok() && files == FILES,
        json!({ "updated": again.is_ok(), "allFiles": files == FILES }),
    );
    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "the second server stops");
    j.finish();
}

fn walkdir_count(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| match entry.path() {
            path if path.is_dir() => walkdir_count(&path),
            _ => 1,
        })
        .sum()
}
