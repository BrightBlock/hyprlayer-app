use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use hyprlayer_core::WorktreeMode;
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::symlinks::folder_link;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, server_binary, text};

const IGNORED: &str = "*.log\nnode_modules/\nvendor/\n/cache\n/.env\n";
const SETTINGS: &str = "[worktree]\ncopy = [\".env\"]\n";
const FILES: [&str; 3] = ["keep.txt", "run.log", "deep/more.log"];

const PLAIN: &str = "data";
const AMONG_IGNORED: &str = "raw/set";
const GITIGNORED: &str = "cache";
const EXCLUDED: &str = "local";
const IN_IGNORED: &str = "node_modules/pkg";
const LINKS: [&str; 5] = [PLAIN, AMONG_IGNORED, GITIGNORED, EXCLUDED, IN_IGNORED];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worktree_links() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".gitignore", IGNORED),
            (".hyprlayer/settings.toml", SETTINGS),
        ],
    );
    write(&repo.join(".env"), "KEY=1\n");
    append(&repo.join(".git/info/exclude"), "/local\n");
    let outside = sandbox.home.join("outside");
    let mut j = Journey::new("worktree_links", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let thoughts = sandbox.home.join("thoughts");
    let notes = repo.join("thoughts/shared");
    fill(&notes);

    j.step("link folders from outside into the worktree");
    let view = create_workstream(&mut j, &client, &project, "Linked").await;
    let id = text(&view, "/item/id");
    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
    for file in [
        "raw/notes.log",
        "node_modules/.pnpm/dep@1/index.js",
        "vendor/junk.txt",
        "vendor/clone/work.txt",
    ] {
        write(&worktree.join(file), "x\n");
    }
    sandbox.git(&worktree.join("vendor/clone"), &["init", "--quiet"]);
    for link in LINKS {
        fill(&outside.join(link));
        folder_link(outside.join(link), worktree.join(link)).expect("link a folder");
    }
    folder_link(
        worktree.join("node_modules/.pnpm/dep@1"),
        worktree.join("node_modules/dep"),
    )
    .expect("link a package to its store");
    let deep = "a-folder-name-of-forty-characters-or-so/".repeat(8);
    write(
        &worktree.join("node_modules").join(deep).join("deep.js"),
        "x\n",
    );
    read_only(&worktree.join("node_modules/.pnpm/dep@1/index.js"));
    let through = LINKS.map(|link| intact(&worktree.join(link)));
    j.guard(
        "every linked folder reads through the worktree",
        through.iter().all(|read| *read),
        json!(through),
    );

    j.step("archive");
    let archived = archive(&mut j, &client, &id).await;
    unharmed(&mut j, "archive", &outside, &notes);
    let left = |path: &str| archived.join(path).symlink_metadata().is_ok();
    j.guard(
        "archive prunes the ignored files and keeps the copied ones, a nested repository and the links",
        !worktree.exists()
            && ["node_modules", "vendor/junk.txt", "raw/notes.log"]
                .iter()
                .all(|path| !left(path))
            && [".env", "vendor/clone/work.txt", PLAIN, AMONG_IGNORED]
                .iter()
                .all(|path| left(path)),
        json!({
            "node_modules": left("node_modules"),
            "junk": left("vendor/junk.txt"),
            "log": left("raw/notes.log"),
            "env": left(".env"),
            "nested_repository": left("vendor/clone/work.txt"),
            "links": [left(PLAIN), left(AMONG_IGNORED)],
        }),
    );

    j.step("restore");
    j.call(
        &client,
        Request::RestoreWorkstream {
            id: id.clone(),
            target: None,
        },
    )
    .await
    .expect("restore_workstream");
    let back = [PLAIN, AMONG_IGNORED].map(|link| intact(&worktree.join(link)));
    j.guard(
        "the links work again after a restore",
        back.iter().all(|read| *read),
        json!(back),
    );

    j.step("archive again and purge");
    let archived = archive(&mut j, &client, &id).await;
    j.call(
        &client,
        Request::DeleteArchivedWorkstream { id: id.clone() },
    )
    .await
    .expect("delete_archived_workstream");
    j.guard(
        "purge removes the archive",
        !archived.exists(),
        json!({ "archive_exists": archived.exists() }),
    );
    unharmed(&mut j, "purge", &outside, &notes);

    j.step("a create that fails after the project's own hook linked a folder");
    let hooked = outside.join("hooked");
    fill(&hooked);
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().expect("the hooks folder")).expect("make it");
    hyprlayer_core::process::write_executable(&hook, link_hook(&hooked)).expect("write the hook");
    std::fs::remove_dir_all(thoughts.join("global")).expect("remove the global folder");
    write(&thoughts.join("global"), "not a folder\n");
    let root = worktree.parent().expect("the worktrees folder").to_owned();
    let failed = j
        .call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Rolled back".into(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: None,
                branch_prefix: None,
            },
        )
        .await;
    let folders: Vec<PathBuf> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    let known = sandbox.worktrees(&repo).len();
    j.guard(
        "the failed create leaves no worktree",
        failed.is_err() && folders.is_empty() && known == 1,
        json!({ "failed": failed.is_err(), "folders": folders.len(), "git_worktrees": known }),
    );
    j.guard(
        "the hook ran, and the folder it linked and thoughts keep their files",
        repo.join("hook-ran").exists() && intact(&hooked) && intact(&notes),
        json!({
            "ran": repo.join("hook-ran").exists(),
            "files": survivors(&hooked),
            "thoughts": survivors(&notes),
        }),
    );

    j.step("claude removes a worktree of its own while the server is down");
    server.shutdown(&client).await;
    let own = repo.join(".claude/worktrees/side");
    std::fs::remove_file(&hook).expect("remove the hook");
    sandbox.git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "worktree-side",
            ".claude/worktrees/side",
        ],
    );
    folder_link(&hooked, own.join("linked")).expect("link a folder");
    claude_removes(&sandbox, &own);
    j.guard(
        "claude's worktree is gone, and the folder it linked keeps its files",
        !own.exists() && intact(&hooked),
        json!({ "worktree_exists": own.exists(), "files": survivors(&hooked) }),
    );
    j.finish();
}

async fn archive(
    j: &mut Journey,
    client: &hyprlayer_server::client::RpcClient,
    id: &str,
) -> PathBuf {
    j.call(
        client,
        Request::ArchiveWorkstream {
            id: id.to_string(),
            skip_scripts: true,
        },
    )
    .await
    .expect("archive_workstream");
    let listed = j
        .call(client, Request::ListArchivedWorkstreams {})
        .await
        .expect("list_archived_workstreams");
    PathBuf::from(text(&listed, "/0/archive_path"))
}

fn unharmed(j: &mut Journey, after: &str, outside: &Path, notes: &Path) {
    let folders: Vec<(String, PathBuf)> = LINKS
        .iter()
        .map(|link| (link.to_string(), outside.join(link)))
        .chain([("thoughts/shared".to_string(), notes.to_owned())])
        .collect();
    let files: Value = folders
        .iter()
        .map(|(name, dir)| (name.clone(), json!(survivors(dir))))
        .collect::<serde_json::Map<_, _>>()
        .into();
    j.guard(
        &format!("{after} leaves every file behind a link where it is"),
        folders.iter().all(|(_, dir)| intact(dir)),
        files,
    );
}

fn link_hook(target: &Path) -> String {
    let target: PathBuf = target.components().collect();
    let link = match cfg!(windows) {
        true => format!("cmd //c mklink //J hooked '{}'", target.display()),
        false => format!("ln -s '{}' hooked", target.display()),
    };
    format!(
        "#!/bin/sh\n{link} > /dev/null && touch \"$(git rev-parse --git-common-dir)/../hook-ran\"\n"
    )
}

fn claude_removes(sandbox: &Sandbox, worktree: &Path) {
    let mut hook = std::process::Command::new(server_binary())
        .args(["hook", "claude", "WorktreeRemove"])
        .env_clear()
        .envs(sandbox.server_env())
        .current_dir(&sandbox.home)
        .stdin(Stdio::piped())
        .spawn()
        .expect("run the hook");
    let payload = json!({ "worktree_path": worktree }).to_string();
    hook.stdin
        .take()
        .expect("the hook's stdin")
        .write_all(payload.as_bytes())
        .expect("send the payload");
    assert!(hook.wait().expect("wait for the hook").success());
}

fn read_only(path: &Path) {
    let mut permissions = path.metadata().expect("read the mode").permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions).expect("make it read-only");
}

fn fill(dir: &Path) {
    for file in FILES {
        write(&dir.join(file), "x\n");
    }
}

fn survivors(dir: &Path) -> Vec<&'static str> {
    FILES
        .into_iter()
        .filter(|file| std::fs::read(dir.join(file)).is_ok_and(|bytes| bytes == b"x\n"))
        .collect()
}

fn intact(dir: &Path) -> bool {
    survivors(dir).len() == FILES.len()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent folder")).expect("make the folder");
    std::fs::write(path, content).expect("write a file");
}

fn append(path: &Path, line: &str) {
    let before = std::fs::read_to_string(path).unwrap_or_default();
    write(path, &format!("{before}{line}"));
}
