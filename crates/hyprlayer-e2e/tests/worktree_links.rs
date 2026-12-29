use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::WorktreeMode;
use hyprlayer_e2e::flows::{claude_removes, create_workstream, onboard_and_import};
use hyprlayer_e2e::symlinks::{folder_link, is_junction, remove_symlink};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};

const IGNORED: &str = "*.log\nnode_modules/\nvendor/\n/cache\n/.env\n";
const SETTINGS: &str = "[worktree]\ncopy = [\".env\"]\n";
const LOCK_REASON: &str = "an agent works here";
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

    j.step("archive a worktree whose own folder was replaced by a link");
    let view = create_workstream(&mut j, &client, &project, "Aliased").await;
    let id = text(&view, "/item/id");
    let alias = PathBuf::from(text(&view, "/item/worktreePath"));
    let moved = outside.join("moved");
    fill(&alias);
    std::fs::rename(&alias, &moved).expect("move the worktree");
    folder_link(&moved, &alias).expect("link it back");
    archive(&mut j, &client, &id).await;
    let spared = intact(&moved) || !cfg!(windows);
    j.guard(
        "on Windows the prune deletes nothing behind it",
        spared,
        json!({ "spared": spared }),
    );
    j.call(&client, Request::DeleteArchivedWorkstream { id })
        .await
        .expect("delete_archived_workstream");
    let kept = moved.join("README.md").exists() && moved.join("keep.txt").exists();
    j.guard(
        "purge leaves the folder behind it",
        kept,
        json!({ "kept": kept }),
    );
    std::fs::remove_dir_all(&moved).expect("remove the moved worktree");
    sandbox.git(&repo, &["worktree", "prune"]);

    j.step("a create that fails after the project's own hook linked a folder");
    let hooked = outside.join("hooked");
    fill(&hooked);
    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().expect("the hooks folder")).expect("make it");
    hyprlayer_core::process::write_executable(&hook, link_hook(&hooked)).expect("write the hook");
    let own = thoughts.join("repos/demo/e2e");
    std::fs::remove_dir_all(&own).expect("remove the user's folder");
    write(&own, "not a folder\n");
    sandbox.git(&thoughts, &["add", "-A"]);
    sandbox.git(&thoughts, &["commit", "-qm", "drop the user's notes"]);
    let root = worktree.parent().expect("the worktrees folder").to_owned();
    let failed = fails_to_create(&mut j, &client, &project, "Rolled back").await;
    let folders = folders_in(&root);
    let known = sandbox.worktrees(&repo).len();
    j.guard(
        "the failed create leaves no worktree",
        failed && folders.is_empty() && known == 1,
        json!({ "failed": failed, "folders": folders.len(), "git_worktrees": known }),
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

    j.step("a create that fails after the hook also locked the worktree");
    let script = format!(
        "{}git worktree lock --reason '{LOCK_REASON}' \"$PWD\"\n",
        link_hook(&hooked)
    );
    hyprlayer_core::process::write_executable(&hook, script).expect("write the hook");
    let failed = fails_to_create(&mut j, &client, &project, "Locked").await;
    let links: Vec<bool> = folders_in(&root)
        .iter()
        .map(|folder| intact(&folder.join("hooked")))
        .collect();
    j.guard(
        "the locked worktree stays, and its link still works",
        failed && links == [true],
        json!({ "failed": failed, "links": links }),
    );
    let named = sandbox.server_log().contains(LOCK_REASON);
    j.guard(
        "the log says why it stayed",
        named,
        json!({ "names_the_lock_reason": named }),
    );

    j.step("claude removes a worktree of its own while the server is down");
    server.shutdown(&client).await;
    std::fs::remove_file(&hook).expect("remove the hook");
    let side = |name: &str| {
        let own = format!(".claude/worktrees/{name}");
        let branch = format!("worktree-{name}");
        sandbox.git(&repo, &["worktree", "add", "--quiet", "-b", &branch, &own]);
        folder_link(&hooked, repo.join(&own).join("linked")).expect("link a folder");
        repo.join(own)
    };
    let own = side("side");
    claude_removes(&sandbox, &own);
    j.guard(
        "claude's worktree is gone, and the folder it linked keeps its files",
        !own.exists() && intact(&hooked),
        json!({ "worktree_exists": own.exists(), "files": survivors(&hooked) }),
    );

    j.step("claude removes a worktree of its own that is locked");
    let locked = side("locked");
    sandbox.git(&repo, &["worktree", "lock", ".claude/worktrees/locked"]);
    claude_removes(&sandbox, &locked);
    j.guard(
        "the locked worktree stays, and its link still works",
        intact(&locked.join("linked")),
        json!({ "files_through_the_link": survivors(&locked.join("linked")) }),
    );

    j.step("claude removes a folder that is a link to another project's worktree");
    let other = sandbox.fixture_repo("other", &[("README.md", "# other\n")]);
    let theirs = sandbox.home.join("their-worktree");
    sandbox.git(
        &other,
        &["worktree", "add", "--quiet", &theirs.display().to_string()],
    );
    folder_link(&hooked, theirs.join("linked")).expect("link a folder");
    let alias = repo.join(".claude/worktrees/alias");
    folder_link(&theirs, &alias).expect("link the worktree");
    claude_removes(&sandbox, &alias);
    let kept = theirs.join("README.md").exists() && intact(&theirs.join("linked"));
    j.guard(
        "the other project's worktree and its link are as they were",
        kept,
        json!({ "kept": kept }),
    );
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worktree_seed_links() {
    let sandbox = Sandbox::new();
    let settings = r#"[worktree]
copy = [
  "local.env",
  "secrets",
  "nested/sub/deep.env",
  "tracked.env",
  "case.env",
  "hooked",
  "hardlinked.env",
  "plain.env",
  "plain.*",
  "locked.env",
  "nested_ok",
  "from-link.env",
  "*.local",
]
"#;
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".hyprlayer/settings.toml", settings),
        ],
    );
    let outside = sandbox.home.join("outside");
    for file in [
        "file",
        "in-folder",
        "deep.env",
        "case-file",
        "hooked-file",
        "ws-hardlinked",
    ] {
        write(&outside.join(file), "mine\n");
    }
    write(&outside.join("source.env"), "from-link\n");
    let thoughts_outside = outside.join("thoughts-target");
    std::fs::create_dir_all(&thoughts_outside).expect("create a thoughts target outside");

    let git = |args: &[&str]| sandbox.git(&repo, args);
    git(&["config", "core.symlinks", "true"]);
    git(&["checkout", "--quiet", "-b", "linked"]);
    let link_text = sandbox.home.join("link-text");
    for (name, to) in [
        ("local.env", outside.join("file")),
        ("secrets", outside.clone()),
        ("nested/sub", outside.clone()),
        ("CASE.env", outside.join("case-file")),
    ] {
        write(&link_text, &to.display().to_string());
        let blob = git(&[
            "hash-object",
            "-w",
            "--no-filters",
            &link_text.display().to_string(),
        ]);
        let entry = format!("120000,{blob},{name}");
        git(&["update-index", "--add", "--cacheinfo", &entry]);
    }
    write(&repo.join("tracked.env"), "tracked\n");
    git(&["add", "tracked.env"]);
    git(&[
        "commit",
        "--quiet",
        "--message",
        "Add links and tracked file",
    ]);

    git(&["checkout", "--quiet", "-b", "linked-thoughts", "main"]);
    write(&link_text, &thoughts_outside.display().to_string());
    let blob = git(&[
        "hash-object",
        "-w",
        "--no-filters",
        &link_text.display().to_string(),
    ]);
    git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("120000,{blob},thoughts"),
    ]);
    git(&["commit", "--quiet", "--message", "Link thoughts outside"]);
    git(&["checkout", "--quiet", "--force", "main"]);

    for file in [
        "local.env",
        "secrets/in-folder",
        "nested/sub/deep.env",
        "case.env",
        "hooked/hooked-file",
        "hardlinked.env",
        "plain.env",
        "nested_ok/a/b.env",
        "glob.local",
    ] {
        write(&repo.join(file), "copied\n");
    }
    write(&repo.join("tracked.env"), "local-edit\n");
    write(&repo.join("locked.env"), "locked\n");
    let past_mtime = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    std::fs::OpenOptions::new()
        .write(true)
        .open(repo.join("plain.env"))
        .expect("open plain.env")
        .set_modified(past_mtime)
        .expect("set past mtime on plain.env");
    set_private_mode(&repo.join("plain.env")).expect("set 0600 on plain.env");
    let mut step1_unlock = UnlockGuard::default();
    step1_unlock.lock_file(&repo.join("locked.env"));
    hyprlayer_e2e::symlinks::symlink(outside.join("source.env"), repo.join("from-link.env"))
        .expect("link a source file");

    let hook = repo.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().expect("the hooks folder")).expect("make it");
    hyprlayer_core::process::write_executable(
        &hook,
        seed_links_hook(&outside, &outside.join("ws-hardlinked")),
    )
    .expect("write the hook");

    let mut j = Journey::new("worktree_seed_links", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;

    j.step("create a workstream on a branch with links and a tracked file where copies go");
    let view = j
        .call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Seed links".into(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some("linked".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create_workstream");
    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
    let kept = [
        "file",
        "in-folder",
        "deep.env",
        "case-file",
        "hooked-file",
        "ws-hardlinked",
    ]
    .map(|file| std::fs::read_to_string(outside.join(file)).is_ok_and(|s| s == "mine\n"));
    let tracked_got_edits =
        std::fs::read_to_string(worktree.join("tracked.env")).is_ok_and(|s| s == "local-edit\n");
    let normal_copied = [
        ("plain.env", "copied\n"),
        ("hardlinked.env", "copied\n"),
        ("nested_ok/a/b.env", "copied\n"),
        ("glob.local", "copied\n"),
        ("from-link.env", "from-link\n"),
    ]
    .map(|(path, want)| std::fs::read_to_string(worktree.join(path)).is_ok_and(|s| s == want));
    let mut error_entries: Vec<String> = view["seed"]["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["entry"].as_str().map(|s| s.replace('\\', "/")))
        .filter(|entry| entry != "case.env")
        .collect();
    error_entries.sort();
    let wanted_errors = [
        "hooked/hooked-file",
        "local.env",
        "nested/sub/deep.env",
        "secrets/in-folder",
    ];
    let has_reasons = view["seed"]["errors"].as_array().is_some_and(|errors| {
        errors
            .iter()
            .all(|e| !e["message"].as_str().unwrap_or("").is_empty())
    });
    j.guard(
        "nothing outside the worktree is written, hard-linked twins stay intact, and tracked local edits arrive",
        kept == [true; 6] && tracked_got_edits,
        json!({ "outside_kept": kept, "tracked_got_edits": tracked_got_edits }),
    );
    j.guard(
        "skipped links are reported in seed.errors and safe files still copy",
        error_entries == wanted_errors && has_reasons && normal_copied == [true; 5],
        json!({
            "error_entries": error_entries,
            "has_reasons": has_reasons,
            "normal_copied": normal_copied,
        }),
    );
    let clone_ok = if cfg!(target_os = "macos") {
        let probe_dst = worktree.join(".e2e-clone-probe");
        let can_clone = std::process::Command::new("/bin/cp")
            .arg("-c")
            .arg(repo.join("plain.env"))
            .arg(&probe_dst)
            .status()
            .is_ok_and(|s| s.success());
        let _ = std::fs::remove_file(&probe_dst);
        if can_clone {
            let preserved = std::fs::metadata(worktree.join("plain.env"))
                .and_then(|m| m.modified())
                .ok()
                == Some(past_mtime);
            j.note(
                "apfs_clone_check",
                json!({ "ran": true, "mtime_preserved": preserved }),
            );
            preserved
        } else {
            j.note(
                "apfs_clone_check",
                json!({ "ran": false, "reason": "volume does not support APFS clones" }),
            );
            true
        }
    } else {
        j.note(
            "apfs_clone_check",
            json!({ "ran": false, "reason": "macOS APFS only" }),
        );
        true
    };
    j.guard(
        "on macOS APFS, copied files are cloned and preserve modification time",
        clone_ok,
        json!({ "clone_ok": clone_ok }),
    );
    let copied_locked = worktree.join("locked.env");
    step1_unlock.track(copied_locked.clone());
    let locked_copied = std::fs::read_to_string(&copied_locked).is_ok_and(|s| s == "locked\n");
    let attrs_ok = if cfg!(target_os = "macos") {
        is_unlocked_macos(&copied_locked) && is_private_mode(&worktree.join("plain.env"))
    } else if cfg!(windows) {
        copied_locked
            .metadata()
            .is_ok_and(|m| m.permissions().readonly())
            && worktree
                .join("plain.env")
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                == Some(past_mtime)
    } else {
        is_private_mode(&worktree.join("plain.env"))
    };
    let no_temp_left = !has_seed_temp(&worktree);
    drop(step1_unlock);
    j.guard(
        "locked or read-only sources copy cleanly with mode and mtime preserved and leave no staging files",
        locked_copied && attrs_ok && no_temp_left,
        json!({
            "locked_copied": locked_copied,
            "attrs_ok": attrs_ok,
            "no_temp_left": no_temp_left,
        }),
    );

    j.step("create a workstream on a branch whose thoughts path links outside");
    std::fs::remove_file(&hook).expect("remove the hook");
    let linked_thoughts = j
        .call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Linked thoughts".into(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some("linked-thoughts".into()),
                branch_prefix: None,
            },
        )
        .await;
    let thoughts_outside_empty = std::fs::read_dir(&thoughts_outside)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);
    let thoughts_error = linked_thoughts.as_ref().ok().and_then(|v| {
        v["seed"]["errors"]
            .as_array()?
            .iter()
            .find(|e| e["entry"] == json!("thoughts"))
            .and_then(|e| e["message"].as_str())
            .filter(|m| !m.is_empty())
            .map(str::to_string)
    });
    let linked_reprovision = match &linked_thoughts {
        Ok(v) => Some(
            j.call(
                &client,
                Request::ReprovisionWorkstream {
                    id: text(v, "/item/id"),
                },
            )
            .await
            .is_err(),
        ),
        Err(_) => None,
    };
    let still_empty = std::fs::read_dir(&thoughts_outside)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);
    j.guard(
        "creating a workstream succeeds with a tracked thoughts link, reports it in seed.errors, writes nothing behind it, and repair refuses",
        linked_thoughts.is_ok()
            && thoughts_error.is_some()
            && thoughts_outside_empty
            && linked_reprovision == Some(true)
            && still_empty,
        json!({
            "created": linked_thoughts.is_ok(),
            "reported": thoughts_error.is_some(),
            "thoughts_outside_empty": thoughts_outside_empty && still_empty,
            "repair_refused": linked_reprovision,
            "entries": sandbox.listing(&thoughts_outside),
        }),
    );

    j.step("create and repair a workstream with an untracked thoughts link into the user's notes");
    let notes_demo = sandbox.home.join("thoughts/repos/demo");
    let before_notes = sandbox.listing(&notes_demo);
    hyprlayer_core::process::write_executable(&hook, link_as_hook(&notes_demo, "thoughts"))
        .expect("write the thoughts link hook");
    let own_thoughts = j
        .call(
            &client,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Own thoughts link".into(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: None,
                branch_prefix: None,
            },
        )
        .await;
    std::fs::remove_file(&hook).expect("remove the thoughts link hook");
    let own_has_thoughts_error = own_thoughts.as_ref().ok().is_some_and(|v| {
        v["seed"]["errors"]
            .as_array()
            .is_some_and(|errs| errs.iter().any(|e| e["entry"] == json!("thoughts")))
    });
    let after_create_notes = sandbox.listing(&notes_demo);
    let own_reprovision = match &own_thoughts {
        Ok(v) => Some(
            j.call(
                &client,
                Request::ReprovisionWorkstream {
                    id: text(v, "/item/id"),
                },
            )
            .await
            .is_ok(),
        ),
        Err(_) => None,
    };
    let after_repair_notes = sandbox.listing(&notes_demo);
    let own_still_linked = own_thoughts.as_ref().ok().is_some_and(|v| {
        let link = PathBuf::from(text(v, "/item/worktreePath")).join("thoughts");
        link.symlink_metadata().is_ok_and(|m| m.is_symlink())
            || hyprlayer_e2e::symlinks::is_junction(&link)
    });
    j.guard(
        "an untracked thoughts link into the user's notes is left alone with no error on create and repair",
        own_thoughts.is_ok()
            && !own_has_thoughts_error
            && own_reprovision == Some(true)
            && own_still_linked
            && after_create_notes == before_notes
            && after_repair_notes == before_notes,
        json!({
            "created": own_thoughts.is_ok(),
            "thoughts_error": own_has_thoughts_error,
            "repair_ok": own_reprovision,
            "still_linked": own_still_linked,
            "untouched_on_create": after_create_notes == before_notes,
            "untouched_on_repair": after_repair_notes == before_notes,
        }),
    );

    j.step("repair thoughts links when thoughts itself links outside");
    let ws_id = text(&view, "/item/id");
    std::fs::remove_dir_all(worktree.join("thoughts")).expect("remove thoughts dir");
    folder_link(&thoughts_outside, worktree.join("thoughts")).expect("link thoughts outside");
    let reprovision = j
        .call(&client, Request::ReprovisionWorkstream { id: ws_id })
        .await;
    let thoughts_outside_still_empty = std::fs::read_dir(&thoughts_outside)
        .map(|mut d| d.next().is_none())
        .unwrap_or(false);
    j.guard(
        "repairing thoughts refuses a thoughts link and writes nothing behind it",
        reprovision.is_err() && thoughts_outside_still_empty,
        json!({
            "refused": reprovision.is_err(),
            "thoughts_outside_empty": thoughts_outside_still_empty,
            "entries": sandbox.listing(&thoughts_outside),
        }),
    );

    j.step("merge queue copy replaces an existing hard link without writing through it and skips Unicode tracked variants");
    let hard_target = outside.join("hardlinked");
    write(&hard_target, "mine\n");
    std::fs::remove_file(worktree.join("plain.env")).expect("remove copied plain.env");
    std::fs::hard_link(&hard_target, worktree.join("plain.env")).expect("plant a hard link");
    let tracked_nfd = "cafe\u{0301}.env";
    let copy_nfc = "caf\u{00e9}.env";
    write(&worktree.join(tracked_nfd), "tracked-unicode\n");
    write(&repo.join(copy_nfc), "copied\n");
    let tracked_set: std::collections::HashSet<PathBuf> = [PathBuf::from(tracked_nfd)].into();
    let queue_report = hyprlayer_core::worktree::seed::seed_untracked(
        &repo,
        &worktree,
        &["plain.env".into(), copy_nfc.into()],
        &tracked_set,
    );
    let hard_target_kept = std::fs::read_to_string(&hard_target).is_ok_and(|s| s == "mine\n");
    let plain_replaced =
        std::fs::read_to_string(worktree.join("plain.env")).is_ok_and(|s| s == "copied\n");
    let unicode_kept =
        std::fs::read_to_string(worktree.join(tracked_nfd)).is_ok_and(|s| s == "tracked-unicode\n");
    let unicode_errored = queue_report
        .errors
        .iter()
        .any(|e| e.entry == copy_nfc && !e.message.is_empty());
    j.guard(
        "seed_untracked leaves the hard-linked file untouched, writes a fresh copy, and skips the NFC/NFD tracked match",
        hard_target_kept && plain_replaced && unicode_kept && unicode_errored,
        json!({
            "hard_target_kept": hard_target_kept,
            "plain_replaced": plain_replaced,
            "unicode_kept": unicode_kept,
            "unicode_errored": unicode_errored,
        }),
    );

    j.step("merge queue copy refuses a Windows 8.3 short name of a tracked file");
    let long_rel = Path::new("longdirectoryname/longtrackedname.env");
    write(&worktree.join(long_rel), "tracked-long\n");
    let long_tracked: std::collections::HashSet<PathBuf> = [long_rel.to_path_buf()].into();
    let short_rel = Path::new("LONGDI~1/LONGTR~1.ENV");
    let short_name_safe = if cfg!(windows) && worktree.join(short_rel).exists() {
        write(&repo.join(short_rel), "copied\n");
        let short_report = hyprlayer_core::worktree::seed::seed_untracked(
            &repo,
            &worktree,
            &[short_rel.to_string_lossy().into_owned()],
            &long_tracked,
        );
        let long_kept =
            std::fs::read_to_string(worktree.join(long_rel)).is_ok_and(|s| s == "tracked-long\n");
        let short_errored = !short_report.errors.is_empty();
        j.note(
            "short_name_check",
            json!({
                "ran": true,
                "short_rel": short_rel.display().to_string(),
                "long_kept": long_kept,
                "short_errored": short_errored,
            }),
        );
        long_kept && short_errored
    } else {
        j.note(
            "short_name_check",
            json!({
                "ran": false,
                "reason": "8.3 short names are disabled or unsupported on this volume",
            }),
        );
        true
    };
    j.guard(
        "an 8.3 short name of a tracked file is refused when 8.3 names are enabled",
        short_name_safe,
        json!({ "short_name_safe": short_name_safe }),
    );

    j.step("notes watcher leaves a child junction behind a thoughts symlink untouched");
    let canary = create_workstream(&mut j, &client, &project, "Zzz canary").await;
    let canary_shared = PathBuf::from(text(&canary, "/item/worktreePath")).join("thoughts/shared");
    let target_with_child = outside.join("thoughts-with-child");
    std::fs::create_dir_all(&target_with_child).expect("create target_with_child");
    let child_link = target_with_child.join("shared");
    folder_link(notes_demo.join("shared"), &child_link).expect("link child into notes");
    let wt_thoughts = worktree.join("thoughts");
    remove_symlink(&wt_thoughts)
        .or_else(|_| std::fs::remove_dir(&wt_thoughts))
        .expect("remove previous thoughts link");
    hyprlayer_e2e::symlinks::symlink(&target_with_child, &wt_thoughts)
        .expect("symlink thoughts to folder holding child link");
    if cfg!(windows) {
        remove_symlink(&canary_shared).expect("remove canary shared symlink");
        folder_link(notes_demo.join("shared"), &canary_shared)
            .expect("plant canary junction after target worktree");
    }
    client
        .run_backend_health(project.clone())
        .await
        .expect("run_backend_health");
    let watcher_checked = if cfg!(windows) {
        eventually(Duration::from_secs(15), || !is_junction(&canary_shared)).await
    } else {
        true
    };
    let child_untouched = if cfg!(windows) {
        watcher_checked && is_junction(&child_link)
    } else {
        child_link.symlink_metadata().is_ok_and(|m| m.is_symlink())
    };
    let mut target_entries: Vec<String> = std::fs::read_dir(&target_with_child)
        .expect("list target_with_child")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    target_entries.sort();
    j.guard(
        "the notes watcher leaves a child link behind a thoughts symlink untouched",
        child_untouched && target_entries == ["shared"],
        json!({
            "child_untouched": child_untouched,
            "target_entries": target_entries,
        }),
    );

    j.step("failed seed rename leaves destination intact and removes staging file");
    let fail_root = sandbox.home.join("failed-rename");
    let fail_src = fail_root.join("src");
    let fail_dst = fail_root.join("dst");
    let fail_src_file = fail_src.join("locked.env");
    let fail_dst_file = fail_dst.join("locked.env");
    write(&fail_src_file, "new\n");
    write(&fail_dst_file, "existing\n");
    let mut fail_unlock = UnlockGuard::default();
    fail_unlock.lock_file(&fail_src_file);
    let held_dst = if cfg!(windows) {
        Some(
            open_without_delete_sharing(&fail_dst_file)
                .expect("open destination without delete sharing"),
        )
    } else if cfg!(target_os = "macos") {
        fail_unlock.lock_file(&fail_dst_file);
        None
    } else {
        fail_unlock.lock_dir_unix(&fail_dst);
        None
    };
    let fail_report = hyprlayer_core::worktree::seed::seed_worktree(
        &fail_src,
        &fail_dst,
        &["locked.env".to_string()],
    );
    drop(held_dst);
    drop(fail_unlock);
    let fail_errored = fail_report.errors.len() == 1;
    let fail_existing_kept =
        std::fs::read_to_string(&fail_dst_file).is_ok_and(|s| s == "existing\n");
    let fail_no_temp_left = !has_seed_temp(&fail_dst);
    j.guard(
        "a failed rename keeps the existing file intact and leaves no staging file behind",
        fail_errored && fail_existing_kept && fail_no_temp_left,
        json!({
            "errored": fail_errored,
            "existing_kept": fail_existing_kept,
            "no_temp_left": fail_no_temp_left,
        }),
    );

    server.shutdown(&client).await;
    j.finish();
}

async fn fails_to_create(
    j: &mut Journey,
    client: &hyprlayer_server::client::RpcClient,
    project: &str,
    title: &str,
) -> bool {
    j.call(
        client,
        Request::CreateWorkstream {
            project_path: project.to_string(),
            title: title.into(),
            base: None,
            mode: WorktreeMode::Isolated,
            branch: None,
            branch_prefix: None,
        },
    )
    .await
    .is_err()
}

fn folders_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect()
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
    link_as_hook(target, "hooked")
}

fn seed_links_hook(dir_target: &Path, hard_target: &Path) -> String {
    let dir_target: PathBuf = dir_target.components().collect();
    let hard_target: PathBuf = hard_target.components().collect();
    let (dir_link, hard_link) = match cfg!(windows) {
        true => (
            format!("cmd //c mklink //J hooked '{}'", dir_target.display()),
            format!(
                "cmd //c mklink //H hardlinked.env '{}'",
                hard_target.display()
            ),
        ),
        false => (
            format!("ln -s '{}' hooked", dir_target.display()),
            format!("ln '{}' hardlinked.env", hard_target.display()),
        ),
    };
    format!(
        "#!/bin/sh\n{dir_link} > /dev/null && {hard_link} > /dev/null && touch \"$(git rev-parse --git-common-dir)/../hook-ran\"\n"
    )
}

fn link_as_hook(target: &Path, name: &str) -> String {
    let target: PathBuf = target.components().collect();
    let link = match cfg!(windows) {
        true => format!("cmd //c mklink //J {name} '{}'", target.display()),
        false => format!("ln -s '{}' {name}", target.display()),
    };
    format!(
        "#!/bin/sh\n{link} > /dev/null && touch \"$(git rev-parse --git-common-dir)/../hook-ran\"\n"
    )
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

#[derive(Default)]
struct UnlockGuard {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl UnlockGuard {
    fn track(&mut self, path: PathBuf) {
        self.files.push(path);
    }

    fn lock_file(&mut self, path: &Path) {
        self.files.push(path.to_path_buf());
        if cfg!(target_os = "macos") {
            let status = std::process::Command::new("/usr/bin/chflags")
                .arg("uchg")
                .arg(path)
                .status()
                .expect("run chflags uchg");
            assert!(status.success(), "chflags uchg failed");
        } else if cfg!(windows) {
            read_only(path);
        }
    }

    fn lock_dir_unix(&mut self, dir: &Path) {
        self.dirs.push(dir.to_path_buf());
        set_dir_mode(dir, 0o555).expect("make dir read-only");
    }
}

impl Drop for UnlockGuard {
    fn drop(&mut self) {
        for dir in &self.dirs {
            let _ = set_dir_mode(dir, 0o755);
        }
        for path in &self.files {
            if cfg!(target_os = "macos") {
                let _ = std::process::Command::new("/usr/bin/chflags")
                    .arg("nouchg")
                    .arg(path)
                    .status();
            } else if cfg!(windows)
                && let Ok(meta) = std::fs::metadata(path)
            {
                let mut perms = meta.permissions();
                // WHY: Windows cleanup needs to clear the read-only attribute set by this test.
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(path, perms);
            }
        }
    }
}

fn has_seed_temp(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(".hyprlayer-seed-") {
            return true;
        }
        entry.file_type().is_ok_and(|t| t.is_dir()) && has_seed_temp(&entry.path())
    })
}

#[cfg(unix)]
fn set_private_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_private_mode(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn is_private_mode(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o777 == 0o600)
}

#[cfg(not(unix))]
fn is_private_mode(_path: &Path) -> bool {
    true
}

#[cfg(unix)]
fn set_dir_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_dir_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn is_unlocked_macos(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|m| m.st_flags() == 0)
}

#[cfg(not(target_os = "macos"))]
fn is_unlocked_macos(_path: &Path) -> bool {
    true
}

#[cfg(windows)]
fn open_without_delete_sharing(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
}

#[cfg(not(windows))]
fn open_without_delete_sharing(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::other("windows only"))
}
