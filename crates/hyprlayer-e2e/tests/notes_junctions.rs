use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::symlinks::{folder_link, is_junction, refuse_symlinks, remove_symlink};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;

const LOOK: Duration = Duration::from_secs(30);
const RULE: &str = "/thoughts/";
const LOCK: &str = "Hyprlayer keeps this file here on purpose. It stops Git from deleting your notes. Please don't remove it.\n";
const LINKS: [&str; 3] = ["e2e", "shared", "global"];
const FOLDERS: [&str; 3] = ["repos/demo/e2e", "repos/demo/shared", "global"];
const NOTES: [&str; 3] = ["top.md", "plans/one.md", "plans/deep/two.md"];

type Commands = &'static [&'static [&'static str]];

const COMMIT: &[&str] = &["commit", "--allow-empty", "--quiet", "-m", "x"];
const BACK: &[&str] = &["reset", "--hard", "HEAD~1"];

const COMMANDS: &[(&str, Commands)] = &[
    ("", &[&["add", "-A"], &["reset", "--hard"]]),
    ("", &[&["add", "-A"], COMMIT, BACK]),
    (
        "",
        &[
            &["add", "-A"],
            COMMIT,
            &["checkout", "--detach", "HEAD~1"],
            &["checkout", "-"],
            BACK,
        ],
    ),
    ("", &[&["add", "-f", "thoughts"], &["reset", "--hard"]]),
    ("", &[&["stash", "--include-untracked"], &["stash", "drop"]]),
    ("", &[&["stash", "--all"], &["stash", "drop"]]),
    ("", &[&["clean", "-fdx"]]),
    ("", &[&["clean", "-fdX"]]),
    ("", &[&["clean", "-ffdx"]]),
    ("", &[&["clean", "-ffdX"]]),
    ("thoughts", &[&["add", "-f", "."], &["reset", "--hard"]]),
    (
        "thoughts",
        &[&["add", "-f", "."], COMMIT, &["rm", "-rqf", "."], BACK],
    ),
    ("thoughts", &[&["stash", "--all"], &["stash", "drop"]]),
    ("thoughts", &[&["clean", "-ffdx"]]),
];

const ON_ONE_LINK: &[(&str, Commands)] = &[
    (
        "",
        &[
            &["add", "-f", "thoughts/shared/top.md"],
            &["reset", "--hard"],
        ],
    ),
    ("", &[&["clean", "-ffdx", "thoughts/shared"]]),
    ("thoughts", &[&["clean", "-ffdx", "shared"]]),
    ("thoughts/shared", &[&["add", "-A"], &["reset", "--hard"]]),
    (
        "thoughts/shared",
        &[&["add", "-f", "."], &["reset", "--hard"]],
    ),
    ("thoughts/shared", &[&["clean", "-ffdx"]]),
];

struct Notes {
    root: PathBuf,
}

impl Notes {
    fn new(sandbox: &Sandbox) -> Self {
        let root = sandbox.home.join("thoughts");
        let notes = Self { root };
        notes.fill();
        sandbox.git(&notes.root, &["add", "--all"]);
        sandbox.git(&notes.root, &["commit", "--quiet", "--message", "Notes"]);
        notes
    }

    fn all(&self) -> impl Iterator<Item = PathBuf> + '_ {
        FOLDERS
            .into_iter()
            .flat_map(|folder| NOTES.map(|note| self.root.join(folder).join(note)))
    }

    fn fill(&self) {
        self.all().for_each(|note| write(&note, "kept only here\n"));
    }

    fn lost(&self) -> Vec<String> {
        self.all()
            .filter(|note| std::fs::read(note).ok().as_deref() != Some(b"kept only here\n"))
            .map(|note| {
                let within = note.strip_prefix(&self.root).expect("a note");
                within.display().to_string().replace('\\', "/")
            })
            .collect()
    }
}

// WHY: the pinned CLI makes a project's links only as real ones, so Windows starts refusing them after the import.
async fn linked(
    j: &mut Journey,
    sandbox: &Sandbox,
    repo: &Path,
) -> (Server, Arc<RpcClient>, String, Notes) {
    let server = Server::start(sandbox).await;
    let client = server.client();
    let project = onboard_and_import(j, &client, sandbox, repo).await;
    let notes = Notes::new(sandbox);
    server.shutdown(&client).await;
    refuse_symlinks();
    as_junctions(&notes, repo);
    let server = Server::start(sandbox).await;
    let client = server.client();
    (server, client, project, notes)
}

fn as_junctions(notes: &Notes, checkout: &Path) {
    for (link, folder) in LINKS.into_iter().zip(FOLDERS) {
        let link = checkout.join("thoughts").join(link);
        remove_symlink(&link).expect("take a link out");
        folder_link(notes.root.join(folder), &link).expect("link the notes");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notes_survive_git() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("notes_survive_git", &sandbox);
    let (_server, client, project, notes) = linked(&mut j, &sandbox, &repo).await;

    j.step("link the notes into a project and a workstream");
    let view = create_workstream(&mut j, &client, &project, "Linked").await;
    let id = text(&view, "/item/id");
    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
    let inside = [&repo, &worktree].map(|checkout| links_stay_inside(&sandbox, checkout));
    assert_eq!(inside, [true; 2], "every link's target is in the sandbox");
    for (name, checkout) in [("project", &repo), ("workstream", &worktree)] {
        let right = eventually(LOOK, || protected_as_needed(&repo, checkout)).await;
        j.guard(
            &format!("the {name}'s links have the guards Windows junctions need, and no others"),
            right,
            json!({ "right": right }),
        );
    }

    j.step("run git's commands in the project");
    for (at, commands) in COMMANDS {
        survives(&mut j, &sandbox, &notes, &repo, at, commands);
        relink_by_hand(&notes, &repo);
        let _ = client.run_backend_health(project.clone()).await;
        let back = eventually(LOOK, || protected_as_needed(&repo, &repo)).await;
        assert!(back, "the project's links are back after {commands:?}");
    }

    j.step("run git's commands in the workstream");
    for (at, commands) in COMMANDS.iter().chain(ON_ONE_LINK) {
        survives(&mut j, &sandbox, &notes, &worktree, at, commands);
        let relink = Request::ReprovisionWorkstream { id: id.clone() };
        client.call(relink).await.expect("repair the links");
        let back = protected_as_needed(&repo, &worktree);
        assert!(back, "the workstream's links are back after {commands:?}");
    }

    j.step("read the workstream in Hyprlayer and sync the notes");
    let status = client.worktree_git_status(id.clone()).await;
    let status = json!(status.expect("worktree_git_status"));
    let changed = [&status["staged"], &status["unstaged"]];
    let found = client
        .worktree_search_files(id.clone(), "one.md".into(), 10)
        .await
        .expect("worktree_search_files");
    j.guard(
        "its changes and its file search hold no notes",
        changed.iter().all(|files| *files == &json!([])) && found.is_empty(),
        json!({ "changed": changed, "found": found }),
    );
    write(&notes.root.join(FOLDERS[1]).join("new.md"), "new\n");
    let synced = client.sync_thoughts(project.clone(), None).await;
    let committed = sandbox
        .git(&notes.root, &["status", "--porcelain"])
        .is_empty();
    j.guard(
        "a sync from the project commits a new note",
        synced.is_ok() && committed,
        json!({ "error": synced.err(), "committed": committed }),
    );

    j.step("archive the workstream and restore it");
    let archive = Request::ArchiveWorkstream {
        id: id.clone(),
        skip_scripts: true,
    };
    j.call(&client, archive).await.expect("archive_workstream");
    let restore = Request::RestoreWorkstream {
        id: id.clone(),
        target: None,
    };
    j.call(&client, restore).await.expect("restore_workstream");
    let back = protected_as_needed(&repo, &worktree);
    let quiet = !sandbox.server_log().contains("the prune left some of");
    j.guard(
        "its links and their guards are back, and every note is there",
        back && quiet && notes.lost().is_empty(),
        json!({ "back": back, "quiet": quiet, "lost": notes.lost() }),
    );

    j.step("remove the worktree from the project");
    let path = worktree.display().to_string();
    let remove: &[&str] = &["worktree", "remove", "--force", &path];
    let ran = git(&sandbox, &repo, remove);
    j.event("git", json!({ "ran": remove, "said": ran }));
    let (lost, listed) = (notes.lost(), sandbox.worktrees(&repo).len());
    j.guard(
        "git no longer lists it and every note is there",
        listed == 1 && lost.is_empty(),
        json!({ "listed": listed, "lost": lost }),
    );

    j.step("a sync that meets the lock which protects notes");
    let lock = notes.root.join(".git/index.lock");
    write(&lock, LOCK);
    let refused = j
        .call(
            &client,
            Request::SyncThoughts {
                path: project.clone(),
                message: None,
            },
        )
        .await
        .err();
    std::fs::remove_file(&lock).expect("take the lock out");
    let remedy = refused.and_then(|e| e.remedy).unwrap_or_default();
    j.guard(
        "nobody is told to delete it",
        !remedy.is_empty() && !remedy.contains("delete"),
        json!({ "remedy": remedy }),
    );
    j.finish();
}

fn survives(
    j: &mut Journey,
    sandbox: &Sandbox,
    notes: &Notes,
    checkout: &Path,
    at: &str,
    commands: Commands,
) {
    for args in commands {
        let ran = git(sandbox, &checkout.join(at), args);
        j.event("git", json!({ "at": at, "ran": args, "said": ran }));
    }
    let lost = notes.lost();
    let ran: Vec<String> = commands.iter().map(|args| args.join(" ")).collect();
    let place = match at {
        "" => "the checkout",
        at => at,
    };
    j.guard(
        &format!("`{}` in {place}", ran.join("`, `")),
        lost.is_empty(),
        json!({ "lost": lost }),
    );
    notes.fill();
}

// WHY: with real links nothing in the app puts back what git took out of a project.
fn relink_by_hand(notes: &Notes, repo: &Path) {
    if cfg!(unix) {
        std::fs::create_dir_all(repo.join("thoughts")).expect("make the folder");
        for (link, folder) in LINKS.into_iter().zip(FOLDERS) {
            let _ = folder_link(notes.root.join(folder), repo.join("thoughts").join(link));
        }
    }
}

fn git(sandbox: &Sandbox, dir: &Path, args: &[&str]) -> Value {
    let ran = std::process::Command::new(&sandbox.git)
        .args(args)
        .current_dir(dir)
        .env_clear()
        .envs(sandbox.server_env())
        .output()
        .expect("run git");
    json!({
        "code": ran.status.code(),
        "stdout": String::from_utf8_lossy(&ran.stdout),
        "stderr": String::from_utf8_lossy(&ran.stderr),
    })
}

fn links_stay_inside(sandbox: &Sandbox, checkout: &Path) -> bool {
    LINKS.iter().all(|link| {
        dunce::canonicalize(checkout.join("thoughts").join(link))
            .is_ok_and(|target| target.starts_with(&sandbox.root))
    })
}

fn protected_as_needed(repo: &Path, checkout: &Path) -> bool {
    let thoughts = checkout.join("thoughts");
    let linked = |is: fn(&Path) -> bool| LINKS.iter().all(|link| is(&thoughts.join(link)));
    let guard = thoughts.join(".git");
    match cfg!(windows) {
        true => {
            linked(is_junction)
                && rules(repo).lines().filter(|line| *line == RULE).count() == 1
                && std::fs::read_to_string(guard.join("index.lock")).is_ok_and(|it| it == LOCK)
                && std::fs::read_to_string(guard.join("info/exclude"))
                    .is_ok_and(|it| it.lines().any(|line| line == "*"))
        }
        false => linked(|link| link.is_symlink()) && !guard.exists() && !rules(repo).contains(RULE),
    }
}

fn rules(repo: &Path) -> String {
    let git = git2::Repository::open(repo).expect("open the repository");
    std::fs::read_to_string(git.path().join("info/exclude")).unwrap_or_default()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent folder")).expect("make the folder");
    std::fs::write(path, content).expect("write a file");
}

// windows: junctions and their guards exist only there; notes_survive_git checks real links on the others
#[cfg(windows)]
mod on_windows {
    use std::os::windows::fs::OpenOptionsExt;

    use hyprlayer_core::WorktreeMode;
    use hyprlayer_e2e::RAW_DESKTOP;
    use hyprlayer_e2e::flows::claude_removes;
    use hyprlayer_e2e::symlinks::symlink;

    use super::*;

    // WHY: twice this in a path is more than the 260 characters most of Windows allows.
    macro_rules! long {
        () => {
            "a-folder-with-a-name-of-a-hundred-characters-which-is-far-longer-than-anyone-would-pick-for-a-folder"
        };
    }

    const MINE: &str = "# mine\r\n*.log";
    // WHY: a look puts a guard back while git removes the worktree, so git waits for the last look to end.
    const SETTLED: Duration = Duration::from_secs(4);
    const REFUSED: &str = "notes_unprotected";
    const INSIDE: [(&str, &[&str]); 5] = [
        ("inner/b", &["/inner/b/thoughts/"]),
        (
            "inner/b/deep",
            &["/deep/thoughts/", "/inner/b/deep/thoughts/"],
        ),
        ("in side/[b]!#", &["/in side/\\[b]!#/thoughts/"]),
        ("bare.git/b", &["/bare.git/b/thoughts/"]),
        (
            concat!("long/", long!(), "/", long!()),
            &[concat!("/long/", long!(), "/", long!(), "/thoughts/")],
        ),
    ];
    const AFTER_REMOVE: [Commands; 4] = [
        &[&["add", "-A"], &["reset", "--hard"]],
        &[&["clean", "-fd"]],
        &[&["stash", "--include-untracked"], &["stash", "drop"]],
        &[&["clean", "-fdx"]],
    ];
    const BESIDE_BARE: [Commands; 3] = [
        &[&["add", "-A"], &["reset", "--hard"]],
        &[&["clean", "-ffdx"]],
        &[&["stash", "-u"]],
    ];
    // WHY: a look's answer is told from the last one's, so rules that keep notes out and bring them back take turns.
    const AROUND: [(&str, bool); 10] = [
        ("*.log\n", false),
        ("!thoughts/\n", true),
        ("*.md\n!README.md\n", false),
        ("*\n!*/\n!*.md\n", true),
        ("/w/\n!thoughts/\n", false),
        ("!/w/thoughts/\n", true),
        ("!/w/thoughts/shared/top.md\n", false),
        ("*\n!w/\n!thoughts/\n!shared/\n!*.md\n", true),
        ("thoughts/*\n!thoughts/shared/\n", false),
        ("\u{feff}!thoughts/\n", true),
    ];
    const SAME_NAME: [(&str, &str, &str); 2] = [
        ("refs/heads/v1", "refs/tags/v1", "v1"),
        (
            "refs/heads/origin/main",
            "refs/remotes/origin/main",
            "origin/main",
        ),
    ];
    const HERE: [&str; 3] = [
        "!/thoughts/\n",
        "*\n!thoughts/\n!shared/\n!*.md\n",
        "\u{feff}!thoughts/\n",
    ];
    const BROUGHT_BACK: &str = "An ignore rule in ";
    const STILL_INSIDE: &str = "is inside another Git checkout";
    const UNREAD: &str = "couldn't check this project's Git data";
    const UNCHECKED: &str = "couldn't check whether an ignore rule in ";
    // WHY: a real one empties what a worktree's junctions lead to, so this one notes what it would have reached.
    const OLD_GIT: &str = r#"#!/bin/sh
case "$*" in
--version) echo 'git version 2.53.0.windows.1'; exit ;;
*'worktree remove'*)
  for at; do :; done
  echo removed >> 'SEEN'
  for note in "$at"/thoughts/*/*; do [ -e "$note" ] && echo "reached $note" >> 'SEEN'; done ;;
esac
exec 'GIT' "$@"
"#;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notes_junctions_adopted() {
        let mut sandbox = Sandbox::new();
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let decoy = sandbox.fixture_repo("decoy", &[("README.md", "# decoy\n")]);
        let mut j = Journey::new("notes_junctions_adopted", &sandbox);
        let (server, client, project, notes) = linked(&mut j, &sandbox, &repo).await;
        let view = create_workstream(&mut j, &client, &project, "Linked").await;
        let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
        let both = [&repo, &worktree];
        assert!(
            eventually(LOOK, || both
                .iter()
                .all(|at| protected_as_needed(&repo, at)))
            .await
        );

        j.step("start on links an older Hyprlayer made without guards");
        server.shutdown(&client).await;
        both.iter().for_each(|at| take_guard_out(at));
        write(&repo.join(".git/info/exclude"), MINE);
        let by_hand = sandbox.home.join("by-hand");
        let at = by_hand.display().to_string();
        sandbox.git(&repo, &["worktree", "add", "--quiet", &at]);
        let made = both.map(|at| link_times(at));
        let server = Server::start(&sandbox).await;
        let client = server.client();
        let guarded = eventually(LOOK, || {
            both.iter().all(|at| protected_as_needed(&repo, at))
        })
        .await;
        let kept = made == both.map(|at| link_times(at)) && notes.lost().is_empty();
        j.guard(
            "both checkouts get the guards, with the same links and notes",
            guarded && kept,
            json!({ "guarded": guarded, "kept": kept }),
        );
        j.guard(
            "the person's own exclude rules stay as they were",
            rules(&repo) == format!("{MINE}\r\n{RULE}\r\n"),
            json!({ "exclude": rules(&repo) }),
        );

        std::fs::remove_dir_all(repo.join("thoughts")).expect("take thoughts/ out");
        look(&client, &project).await;
        let back = eventually(LOOK, || protected_as_needed(&repo, &repo)).await;
        let bare = !by_hand.join("thoughts").exists();
        j.guard(
            "wiped links come back, and a worktree that never had any gets none",
            back && bare && notes.lost().is_empty(),
            json!({ "back": back, "bare": bare, "lost": notes.lost() }),
        );

        j.step("look again at a checkout without its lock, and at one with another lock");
        let locks = both.map(|at| at.join("thoughts/.git/index.lock"));
        std::fs::remove_file(&locks[0]).expect("take the lock out");
        write(&locks[1], "someone else's\n");
        for at in both {
            write(&at.join("thoughts/searchable/found.md"), "x\n");
        }
        let own = worktree.join("thoughts/searchable/.ignore");
        write(&own, "mine\n");
        look(&client, &project).await;
        let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
        let ignore = repo.join("thoughts/searchable/.ignore");
        let back = eventually(LOOK, || read(&locks[0]) == LOCK && read(&ignore) == "!*\n").await;
        let left = read(&locks[1]) == "someone else's\n" && read(&own) == "mine\n";
        j.guard(
            "what is missing is put back, and the person's files stay",
            back && left,
            json!({ "put_back": back, "left": left }),
        );
        write(&locks[1], LOCK);

        j.step("junctions made before now, in worktrees inside the project");
        sandbox.git(&repo, &["init", "--quiet", "--bare", "bare.git"]);
        let inside = INSIDE.map(|(at, _)| repo.join(at));
        for at in &inside {
            // WHY: `mklink` can't make a link at the longest of these paths, but git can move one there.
            let short = sandbox.home.join("short").display().to_string();
            sandbox.git(&repo, &["worktree", "add", "--quiet", "--detach", &short]);
            link_by_hand(&notes, Path::new(&short));
            std::fs::create_dir_all(at.parent().expect("a parent folder")).expect("make it");
            let path = at.display().to_string();
            sandbox.git(&repo, &["worktree", "move", &short, &path]);
        }
        let warned = |row: &Value| row["status"] == "Fail";
        let row = notes_row(&client, &project, warned).await;
        j.guard("the project's settings warn about them", warned(&row), row);
        // WHY: libgit2 makes no repository at a path this long, so the last one gets its line and a warning.
        let ready = || inside[..4].iter().all(|at| protected_as_needed(&repo, at));
        let first = eventually(LOOK, ready).await;
        std::fs::remove_file(inside[0].join("thoughts/.git/index.lock")).expect("take it out");
        look(&client, &project).await;
        let again = eventually(LOOK, ready).await;
        let once = |line: &str| rules(&repo).lines().filter(|it| *it == line).count() == 1;
        let lines = INSIDE.map(|(_, lines)| lines.iter().all(|line| once(line)));
        let alike = git(&sandbox, &repo, &["check-ignore", "in side/b!#/thoughts/x"]);
        j.guard(
            "they get the guards and a line for each checkout around them, which matches nothing else",
            first && again && lines == [true; 5] && alike["code"] == 1,
            json!({ "guarded": [first, again], "once": lines, "alike": alike["code"] }),
        );

        j.step("git removes those worktrees");
        tokio::time::sleep(SETTLED).await;
        for at in inside.iter().rev() {
            let path = at.display().to_string();
            git(&sandbox, &repo, &["worktree", "remove", &path]);
        }
        let left = inside.each_ref().map(|at| only_junctions_left(at));
        j.guard(
            "it leaves their junctions, without the guard repository",
            left == [true; 5] && notes.lost().is_empty(),
            json!({ "left": left, "lost": notes.lost() }),
        );
        for commands in AFTER_REMOVE {
            survives(&mut j, &sandbox, &notes, &repo, "", commands);
        }

        j.step("fetch a branch that has files under thoughts/");
        let origin = sandbox.home.join("origin.git");
        let at = origin.display().to_string();
        sandbox.git(&repo, &["init", "--quiet", "--bare", &at]);
        sandbox.git(&repo, &["remote", "add", "origin", &at]);
        sandbox.git(&repo, &["push", "--quiet", "origin", "main"]);
        let old_notes = commit_with(&repo, "thoughts/shared/top.md");
        let reference = |name: &str| format!("{old_notes}:refs/heads/{name}");
        sandbox.git(
            &repo,
            &["push", "--quiet", "origin", &reference("old-notes")],
        );
        client
            .fetch_project_remote(project.clone())
            .await
            .expect("fetch");
        let row = notes_row(&client, &project, |row| {
            row["detail"]
                .as_str()
                .is_some_and(|it| it.contains("old-notes"))
        })
        .await;
        j.guard(
            "the project's settings name the branch",
            row["status"] == "Fail",
            row,
        );
        let linked = both.iter().all(|at| protected_as_needed(&repo, at));
        j.guard(
            "the links stay",
            linked && notes.lost().is_empty(),
            json!({ "linked": linked, "lost": notes.lost() }),
        );

        j.step("use Hyprlayer's own buttons on that branch");
        let refused = j
            .call(
                &client,
                Request::CreateWorkstream {
                    project_path: project.clone(),
                    title: "In place".into(),
                    base: None,
                    mode: WorktreeMode::Inplace,
                    branch: Some("origin/old-notes".into()),
                    branch_prefix: None,
                },
            )
            .await
            .err();
        j.guard(
            "a workstream in the project doesn't check it out",
            refused.as_ref().is_some_and(|e| e.code == REFUSED) && notes.lost().is_empty(),
            json!({ "error": refused, "lost": notes.lost() }),
        );
        sandbox.git(&repo, &["update-ref", "refs/heads/old-notes", &old_notes]);
        sandbox.git(&repo, &["update-ref", "refs/tags/old-notes", "HEAD"]);
        let refused = j
            .call(
                &client,
                Request::CreateWorkstream {
                    project_path: project.clone(),
                    title: "In place".into(),
                    base: None,
                    mode: WorktreeMode::Inplace,
                    branch: Some("old-notes".into()),
                    branch_prefix: None,
                },
            )
            .await
            .err();
        j.guard(
            "nor does it when a clean tag has the branch's name",
            refused.as_ref().is_some_and(|e| e.code == REFUSED) && notes.lost().is_empty(),
            json!({ "error": refused, "lost": notes.lost() }),
        );
        sandbox.git(&repo, &["update-ref", "-d", "refs/tags/old-notes"]);
        sandbox.git(
            &repo,
            &[
                "push",
                "--quiet",
                "origin",
                &format!("+{}", reference("main")),
            ],
        );
        let id = text(&view, "/item/id");
        let refused = j
            .call(&client, Request::UpdateWorkstreamFromBase { id })
            .await
            .err();
        j.guard(
            "an update from main doesn't merge it",
            refused.as_ref().is_some_and(|e| e.code == REFUSED) && notes.lost().is_empty(),
            json!({ "error": refused, "lost": notes.lost() }),
        );

        j.step("start with git variables that point somewhere else");
        server.shutdown(&client).await;
        both.iter().for_each(|at| take_guard_out(at));
        write(&repo.join(".git/info/exclude"), "");
        sandbox.git(&repo, &["remote", "remove", "origin"]);
        sandbox.git(&repo, &["branch", "-D", "old-notes"]);
        let before = sandbox.listing(&decoy.join(".git"));
        let config = sandbox.read(&decoy.join(".git/config"));
        for (key, value) in [
            ("GIT_DIR", decoy.join(".git")),
            ("GIT_COMMON_DIR", decoy.join(".git")),
            ("GIT_INDEX_FILE", decoy.join(".git/index")),
            ("GIT_WORK_TREE", decoy.clone()),
        ] {
            sandbox.set_env(key, value);
        }
        let _server = Server::start(&sandbox).await;
        let guarded = eventually(LOOK, || {
            both.iter().all(|at| protected_as_needed(&repo, at))
        })
        .await;
        let untouched = sandbox.listing(&decoy.join(".git")) == before
            && sandbox.read(&decoy.join(".git/config")) == config;
        j.guard(
            "the guards still land in the checkouts, and nothing in the other repository",
            guarded && untouched,
            json!({ "guarded": guarded, "untouched": untouched }),
        );
        j.finish();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notes_junctions_refused() {
        let sandbox = Sandbox::new();
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let mut j = Journey::new("notes_junctions_refused", &sandbox);
        let (server, client, project, notes) = linked(&mut j, &sandbox, &repo).await;
        assert!(eventually(LOOK, || protected_as_needed(&repo, &repo)).await);

        j.step("the project's index has files under thoughts/");
        let blob = sandbox.git(&repo, &["rev-parse", "HEAD:README.md"]);
        let entry = format!("100644,{blob},thoughts/shared/top.md");
        sandbox.git(&repo, &["update-index", "--add", "--cacheinfo", &entry]);
        said(&mut j, &client, &project, &repo, &notes, "Git tracks files").await;
        sandbox.git(
            &repo,
            &["update-index", "--force-remove", "thoughts/shared/top.md"],
        );

        for (step, path) in [
            (
                "a branch has files under thoughts/",
                "thoughts/shared/top.md",
            ),
            ("a branch has a file named Thoughts", "Thoughts"),
        ] {
            j.step(step);
            let commit = commit_with(&repo, path);
            sandbox.git(&repo, &["update-ref", "refs/heads/old-notes", &commit]);
            said(
                &mut j,
                &client,
                &project,
                &repo,
                &notes,
                "`old-notes` has files",
            )
            .await;
            cannot_create(&mut j, &client, &sandbox, &project, &repo).await;
        }

        sandbox.git(&repo, &["update-ref", "-d", "refs/heads/old-notes"]);
        for (clean, holds, name) in SAME_NAME {
            j.step(&format!("`{clean}` is clean, and `{holds}` has them"));
            let commit = commit_with(&repo, "thoughts/shared/top.md");
            sandbox.git(&repo, &["update-ref", clean, "HEAD"]);
            sandbox.git(&repo, &["update-ref", holds, &commit]);
            let why = format!("`{name}` has files");
            said(&mut j, &client, &project, &repo, &notes, &why).await;
            // WHY: git makes no worktree from an `origin/main` that could be either.
            if name == "v1" {
                cannot_create(&mut j, &client, &sandbox, &project, &repo).await;
            }
            sandbox.git(&repo, &["update-ref", "-d", clean]);
            sandbox.git(&repo, &["update-ref", "-d", holds]);
        }

        j.step("only an older commit on a branch has them");
        let commit = commit_with(&repo, "Thoughts");
        sandbox.git(&repo, &["update-ref", "refs/heads/old-notes", &commit]);
        let old = sandbox.git(&repo, &["rev-parse", "old-notes"]);
        let tree = sandbox.git(&repo, &["rev-parse", "HEAD^{tree}"]);
        let gone = sandbox.git(&repo, &["commit-tree", &tree, "-p", &old, "-m", "x"]);
        sandbox.git(&repo, &["update-ref", "refs/heads/old-notes", &gone]);
        said(
            &mut j,
            &client,
            &project,
            &repo,
            &notes,
            "Older commits on `old-notes`",
        )
        .await;
        cannot_create(&mut j, &client, &sandbox, &project, &repo).await;
        sandbox.git(&repo, &["update-ref", "-d", "refs/heads/old-notes"]);

        for rules in HERE {
            j.step(&format!("{} brings thoughts/ back", named(rules)));
            write(&repo.join(".gitignore"), rules);
            sandbox.git(&repo, &["add", "--force", ".gitignore"]);
            sandbox.git(&repo, &["commit", "--quiet", "--message", "Rules"]);
            said(&mut j, &client, &project, &repo, &notes, "An ignore rule").await;
            cannot_create(&mut j, &client, &sandbox, &project, &repo).await;
            sandbox.git(&repo, &["reset", "--quiet", "--hard", "HEAD~1"]);
            notes_row(&client, &project, |row| row["status"] == "Pass").await;
        }

        j.step("thoughts/ is the person's own repository");
        server.shutdown(&client).await;
        take_guard_out(&repo);
        let own = repo.join("thoughts");
        sandbox.git(&own, &["init", "--quiet"]);
        sandbox.git(
            &own,
            &["commit", "--quiet", "--allow-empty", "--message", "mine"],
        );
        let server = Server::start(&sandbox).await;
        let client = server.client();
        said(
            &mut j,
            &client,
            &project,
            &repo,
            &notes,
            "a repository or notes folder",
        )
        .await;
        let untouched = sandbox.git(&own, &["log", "--format=%s"]) == "mine"
            && !own.join(".git/index.lock").exists();
        j.guard(
            "it stays as it was",
            untouched,
            json!({ "untouched": untouched }),
        );
        take_guard_out(&repo);
        look(&client, &project).await;
        assert!(eventually(LOOK, || protected_as_needed(&repo, &repo)).await);

        let settings = sandbox.app_config.join("settings.json");
        let before = sandbox.read_json(&settings);
        let outer = sandbox.home.join("outer");
        let at = outer.display().to_string();
        sandbox.git(&repo, &["worktree", "add", "--quiet", "--detach", &at]);
        let (mut server, mut client) = (server, client);
        let other = sandbox.fixture_repo("other", &[("README.md", "# other\n")]);
        sandbox.git(&other, &["init", "--quiet", "--bare", "project.git"]);
        let bare = other.join("project.git");
        let broken = sandbox.home.join("broken");
        write(&broken.join(".git"), "gitdir: ./gone\n");
        for (step, around) in [
            ("new worktrees go inside the project", &repo),
            ("new worktrees go inside another worktree", &outer),
            ("new worktrees go inside another repository", &other),
            ("new worktrees go inside a bare one in there", &bare),
            ("new worktrees go where Git data can't be read", &broken),
        ] {
            j.step(step);
            server.shutdown(&client).await;
            let mut inside = before.clone();
            inside["worktreeRoot"] = json!(around.join("inner"));
            write(&settings, &inside.to_string());
            server = Server::start(&sandbox).await;
            client = server.client();
            cannot_create(&mut j, &client, &sandbox, &project, &repo).await;
        }
        sandbox.git(&repo, &["worktree", "remove", "--force", &at]);

        j.finish();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notes_junctions_brought_back() {
        let sandbox = Sandbox::new();
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let other = sandbox.fixture_repo("other", &[("README.md", "# other\n")]);
        let mut j = Journey::new("notes_junctions_brought_back", &sandbox);
        let (_server, client, project, notes) = linked(&mut j, &sandbox, &repo).await;
        assert!(eventually(LOOK, || protected_as_needed(&repo, &repo)).await);
        let add = |at: &Path| {
            let path = at.display().to_string();
            sandbox.git(&repo, &["worktree", "add", "--quiet", "--detach", &path]);
            link_by_hand(&notes, at);
        };
        let remove = |at: &Path| {
            let path = at.display().to_string();
            git(&sandbox, &repo, &["worktree", "remove", "--force", &path]);
            only_junctions_left(at)
        };
        let has = |repo: &Path, line: &str| rules(repo).lines().any(|it| it == line);

        j.step("an ignore rule brings the archive's folder back");
        let archived = repo.join("archived-contexts/old");
        let own_line = "/archived-contexts/old/thoughts/";
        let excluded = format!("{}/archived-contexts/\n", rules(&repo));
        write(&repo.join(".git/info/exclude"), &excluded);
        add(&archived);
        look(&client, &project).await;
        let guarded = eventually(LOOK, || protected_as_needed(&repo, &archived)).await;
        let quiet = notes_row(&client, &project, |row| row["status"] == "Pass").await;
        let early = has(&repo, own_line);
        write(&repo.join(".gitignore"), "!archived-contexts/\n");
        look(&client, &project).await;
        let line = eventually(LOOK, || has(&repo, own_line)).await;
        look(&client, &project).await;
        tokio::time::sleep(SETTLED).await;
        let row = row_now(&client, &project).await;
        j.guard(
            "an archived worktree needs no line of its own until then",
            guarded && quiet["status"] == "Pass" && !early && line && row["status"] == "Pass",
            json!({
                "guarded": guarded,
                "before": quiet["status"],
                "early": early,
                "line": line,
                "after": row,
            }),
        );
        let left = remove(&archived);
        j.guard(
            "git removes it and leaves its junctions",
            left && notes.lost().is_empty(),
            json!({ "left": left, "lost": notes.lost() }),
        );
        survives(&mut j, &sandbox, &notes, &repo, "", AFTER_REMOVE[0]);
        let _ = std::fs::remove_file(repo.join(".gitignore"));

        j.step("a worktree in another repository, and a branch that has files under thoughts/");
        let commit = commit_with(&repo, "thoughts/shared/top.md");
        sandbox.git(&repo, &["update-ref", "refs/heads/old-notes", &commit]);
        let inside = other.join("w");
        add(&inside);
        write(&inside.join(".gitignore"), "thoughts/\n");
        let row = notes_row(&client, &project, |row| says(row, "`old-notes` has files")).await;
        let line = eventually(LOOK, || has(&other, "/w/thoughts/")).await;
        j.guard(
            "the other repository gets the line all the same",
            line,
            json!({ "line": line, "row": row }),
        );
        sandbox.git(&repo, &["update-ref", "-d", "refs/heads/old-notes"]);

        j.step("the other repository has ignore rules of its own");
        let ignore = other.join(".gitignore");
        let mut warned = Vec::new();
        for (rules, back) in AROUND {
            write(&ignore, rules);
            let why = if back { BROUGHT_BACK } else { STILL_INSIDE };
            let row = notes_row(&client, &project, |row| says(row, why)).await;
            warned.push(says(&row, BROUGHT_BACK));
            j.guard(
                &format!("the settings say what {} does", named(rules)),
                says(&row, why),
                row,
            );
        }
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&ignore)
            .expect("hold the ignore file");
        let row = notes_row(&client, &project, |row| says(row, UNCHECKED)).await;
        drop(held);
        j.guard(
            "they say so when the rules can't be read",
            says(&row, UNCHECKED),
            row,
        );

        j.step("git removes that worktree");
        tokio::time::sleep(SETTLED).await;
        let left = remove(&inside);
        let staged = AROUND.map(|(rules, _)| {
            write(&ignore, rules);
            let said = git(&sandbox, &other, &["add", "-A", "--dry-run"]);
            let said = said["stdout"].as_str().unwrap_or_default();
            said.contains("w/thoughts/")
        });
        j.guard(
            "git there reaches the notes just where the settings said so",
            left && warned == staged,
            json!({ "left": left, "staged": staged, "warned": warned }),
        );
        for (rules, _) in AROUND.iter().filter(|(_, back)| !back) {
            write(&ignore, rules);
            survives(&mut j, &sandbox, &notes, &other, "", AFTER_REMOVE[0]);
        }
        j.finish();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notes_junctions_old_git() {
        let sandbox = Sandbox::new();
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let mut j = Journey::new("notes_junctions_old_git", &sandbox);
        let (server, client, project, notes) = linked(&mut j, &sandbox, &repo).await;
        let view = create_workstream(&mut j, &client, &project, "Linked").await;
        let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
        let both = [&repo, &worktree];
        let ready = || both.iter().all(|at| protected_as_needed(&repo, at));
        assert!(eventually(LOOK, ready).await);
        let exclude = repo.join(".git/info/exclude");
        let unguard = || {
            both.iter().for_each(|at| take_guard_out(at));
            write(&exclude, MINE);
        };

        j.step("Git is older than 2.54, and the links have no guards yet");
        server.shutdown(&client).await;
        unguard();
        let slashed = |path: &Path| path.display().to_string().replace('\\', "/");
        let seen = sandbox.root.join("seen");
        let script = OLD_GIT
            .replace("GIT", &slashed(&sandbox.git))
            .replace("SEEN", &slashed(&seen));
        let shim = sandbox.write_script(&sandbox.root.join("old-git"), &script);
        let settings = sandbox.app_config.join("settings.json");
        let mut pins = sandbox.read_json(&settings);
        pins["binaryOverrides"]["git"] = json!(shim);
        write(&settings, &pins.to_string());
        let server = Server::start(&sandbox).await;
        let client = server.client();
        let row = notes_row(&client, &project, |row| says(row, "Git 2.53.0")).await;
        let guarded = eventually(LOOK, ready).await;
        j.guard(
            "they get both guards, and the project's settings still warn",
            guarded && says(&row, "Git 2.53.0") && notes.lost().is_empty(),
            json!({ "guarded": guarded, "row": row, "lost": notes.lost() }),
        );
        cannot_create(&mut j, &client, &sandbox, &project, &repo).await;

        j.step("one of the two guards can't be written");
        tokio::time::sleep(SETTLED).await;
        unguard();
        for at in both {
            write(&at.join("thoughts/.git/info"), "in the way\n");
        }
        let no_repo = |row: &Value| says(row, ".git keeps Git away");
        let row = notes_row(&client, &project, no_repo).await;
        j.guard(
            "without the repository there is no exclude line either",
            no_repo(&row) && rules(&repo) == MINE,
            json!({ "row": row, "exclude": rules(&repo) }),
        );
        tokio::time::sleep(SETTLED).await;
        unguard();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&exclude)
            .expect("hold the exclude file");
        let no_line = |row: &Value| says(row, "exclude keeps Git away");
        let row = notes_row(&client, &project, no_line).await;
        let made = both.map(|at| at.join("thoughts/.git").exists());
        drop(held);
        j.guard(
            "without the line there is no repository either",
            no_line(&row) && made == [false; 2],
            json!({ "row": row, "made": made }),
        );
        look(&client, &project).await;
        assert!(eventually(LOOK, ready).await);

        j.step("archive the workstream and delete the archive");
        let id = text(&view, "/item/id");
        let archive = Request::ArchiveWorkstream {
            id: id.clone(),
            skip_scripts: true,
        };
        j.call(&client, archive).await.expect("archive");
        let purge = Request::PurgeArchivedWorkstreams { ids: vec![id] };
        j.call(&client, purge).await.expect("purge");
        let archived = repo.join("archived-contexts");
        let left = std::fs::read_dir(&archived).map_or(0, |dir| dir.count());
        j.guard(
            "both are gone, and every note is there",
            !worktree.exists() && left == 0 && notes.lost().is_empty(),
            json!({ "worktree": worktree.exists(), "archives": left, "lost": notes.lost() }),
        );

        j.step("a create that is undone after something else linked the notes");
        let hook = repo.join(".git/hooks/post-checkout");
        let target: PathBuf = notes.root.join(FOLDERS[1]).components().collect();
        let link = format!(
            "#!/bin/sh\nmkdir -p thoughts && cmd //c mklink //J 'thoughts\\shared' '{}' > /dev/null && touch '{}'\n",
            target.display(),
            slashed(&sandbox.root.join("hook-ran")),
        );
        std::fs::create_dir_all(hook.parent().expect("the hooks folder")).expect("make it");
        hyprlayer_core::process::write_executable(&hook, link).expect("write the hook");
        cannot_create(&mut j, &client, &sandbox, &project, &repo).await;
        std::fs::remove_file(&hook).expect("remove the hook");
        let ran = sandbox.root.join("hook-ran").exists();
        let seen = std::fs::read_to_string(&seen).unwrap_or_default();
        let removed = seen.lines().any(|line| line == "removed");
        let reached = seen
            .lines()
            .filter(|line| line.starts_with("reached"))
            .count();
        j.guard(
            "its links were gone before git removed it, and every note is there",
            ran && removed && reached == 0 && notes.lost().is_empty(),
            json!({ "linked": ran, "removed": removed, "reached": reached, "lost": notes.lost() }),
        );

        j.step("claude removes a worktree of its own");
        let own = repo.join(".claude/worktrees/own");
        let at = own.display().to_string();
        sandbox.git(&repo, &["worktree", "add", "--quiet", "--detach", &at]);
        link_by_hand(&notes, &own);
        look(&client, &project).await;
        let guarded = eventually(LOOK, || protected_as_needed(&repo, &own)).await;
        tokio::time::sleep(SETTLED).await;
        claude_removes(&sandbox, &own);
        j.guard(
            "its links go first, and every note is there",
            guarded && !own.exists() && notes.lost().is_empty(),
            json!({ "guarded": guarded, "left": own.exists(), "lost": notes.lost() }),
        );
        j.finish();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notes_junctions_made_again() {
        let sandbox = Sandbox::new();
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let mut j = Journey::new("notes_junctions_made_again", &sandbox);
        let (_server, client, project, notes) = linked(&mut j, &sandbox, &repo).await;
        let view = create_workstream(&mut j, &client, &project, "Linked").await;
        let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
        let id = text(&view, "/item/id");
        let relink = || Request::ReprovisionWorkstream { id: id.clone() };
        assert!(eventually(LOOK, || protected_as_needed(&repo, &worktree)).await);

        j.step("make the links again once a warning's cause is gone");
        let commit = commit_with(&repo, "thoughts/shared/top.md");
        sandbox.git(&repo, &["update-ref", "refs/heads/old-notes", &commit]);
        let before = notes_row(&client, &project, |row| says(row, "`old-notes` has files")).await;
        tokio::time::sleep(SETTLED).await;
        sandbox.git(&repo, &["update-ref", "-d", "refs/heads/old-notes"]);
        j.call(&client, relink())
            .await
            .expect("make the links again");
        tokio::time::sleep(SETTLED).await;
        let after = row_now(&client, &project).await;
        j.guard(
            "the project's settings don't show it again",
            before["status"] == "Fail" && after["status"] == "Pass",
            json!({ "before": before, "after": after }),
        );

        j.step("the worktree's `.git` file points nowhere");
        write(&worktree.join(".git"), "gitdir: ./gone\n");
        let row = notes_row(&client, &project, |row| says(row, UNREAD)).await;
        let links = || LINKS.map(|link| is_junction(&worktree.join("thoughts").join(link)));
        j.guard(
            "the project's settings say so, and its links stay",
            says(&row, UNREAD) && links() == [true; 3] && notes.lost().is_empty(),
            json!({ "row": row, "links": links(), "lost": notes.lost() }),
        );
        std::fs::remove_dir_all(worktree.join("thoughts")).expect("take thoughts/ out");
        let refused = j.call(&client, relink()).await.err();
        j.guard(
            "new links are refused there",
            refused.as_ref().is_some_and(|e| e.code == REFUSED) && links() == [false; 3],
            json!({ "error": refused, "links": links() }),
        );
        j.finish();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notes_junctions_beside_bare() {
        let sandbox = Sandbox::new();
        let seed = sandbox.fixture_repo("seed", &[("README.md", "# demo\n")]);
        let top = sandbox.home.join("code/project");
        let bare = top.join(".bare");
        write(&top.join(".git"), "gitdir: ./.bare\n");
        std::fs::rename(seed.join(".git"), &bare).expect("move the repository");
        sandbox.git(&bare, &["config", "core.bare", "true"]);
        sandbox.git(&top, &["worktree", "add", "--quiet", "demo", "main"]);
        let checkout = top.join("demo");
        let settings = sandbox.app_config.join("settings.json");
        let mut chosen = sandbox.read_json(&settings);
        chosen["worktreeRoot"] = json!(top.join("trees"));
        write(&settings, &chosen.to_string());
        let mut j = Journey::new("notes_junctions_beside_bare", &sandbox);
        let (server, client, project, notes) = linked(&mut j, &sandbox, &checkout).await;

        j.step("create a workstream beside the bare repository");
        let view = create_workstream(&mut j, &client, &project, "Linked").await;
        let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
        assert!(worktree.starts_with(sandbox.as_given(&top)));
        let both = [&checkout, &worktree];
        let guarded =
            eventually(LOOK, || both.iter().all(|at| protected_as_needed(&top, at))).await;
        let row = notes_row(&client, &project, |row| row["status"] == "Pass").await;
        j.guard(
            "both checkouts get junctions with the guards, and no warning",
            guarded && row["status"] == "Pass",
            json!({ "guarded": guarded, "row": row }),
        );

        j.step("the same folder without `core.bare` is a checkout");
        sandbox.git(&bare, &["config", "core.bare", "false"]);
        cannot_create(&mut j, &client, &sandbox, &project, &checkout).await;
        sandbox.git(&bare, &["config", "core.bare", "true"]);

        j.step("git removes both worktrees");
        server.shutdown(&client).await;
        for at in both {
            let path = at.display().to_string();
            git(&sandbox, &top, &["worktree", "remove", "--force", &path]);
        }
        let left = both.map(|at| only_junctions_left(at));
        j.guard(
            "it leaves their junctions, without the guard repository",
            left == [true; 2] && notes.lost().is_empty(),
            json!({ "left": left, "lost": notes.lost() }),
        );
        for commands in BESIDE_BARE {
            survives(&mut j, &sandbox, &notes, &top, "", commands);
        }
        j.finish();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn notes_junctions_swapped() {
        let sandbox = Sandbox::new();
        let probe = sandbox.home.join("probe");
        symlink(&sandbox.cwd, &probe).expect("this account can make symlinks");
        let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
        let mut j = Journey::new("notes_junctions_swapped", &sandbox);
        let server = Server::start(&sandbox).await;
        let client = server.connect_announcing(RAW_DESKTOP).await;
        let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        let notes = Notes::new(&sandbox);
        let view = create_workstream(&mut j, &client, &project, "Linked").await;
        let id = text(&view, "/item/id");
        let worktree = PathBuf::from(text(&view, "/item/worktreePath"));

        j.step("links made where Windows allows symlinks");
        let real = [&repo, &worktree].map(|at| real_links(&notes, at) && !guarded(at));
        j.guard(
            "are symlinks, with no guards",
            real == [true; 2],
            json!(real),
        );

        j.step("a junction that can't be moved while it is swapped");
        let elsewhere = sandbox.home.join("elsewhere");
        write(&elsewhere.join("mine.md"), "x\n");
        folder_link(&elsewhere, repo.join("thoughts/mine")).expect("link the person's folder");
        let shared = repo.join("thoughts/shared");
        server.shutdown(&client).await;
        as_junctions(&notes, &repo);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(&shared)
            .expect("hold the junction");
        let server = Server::start(&sandbox).await;
        let client = server.connect_announcing(RAW_DESKTOP).await;
        let tried = || sandbox.server_log().contains("shared stays a junction");
        let others = || {
            ["e2e", "global"].iter().all(|link| {
                let link = repo.join("thoughts").join(link);
                link.is_symlink() && !is_junction(&link)
            })
        };
        // WHY: a swap takes the link away for a moment, with both its folders there, and looks can follow each other.
        let mut left = Vec::new();
        let settled = eventually(LOOK, || {
            left = left_over(&repo);
            tried() && others() && left.is_empty()
        })
        .await;
        let stayed = is_junction(&shared) && guarded(&repo) && shared.join("top.md").is_file();
        j.guard(
            "it stays, with its guards, and the others are swapped",
            settled && stayed && notes.lost().is_empty(),
            json!({
                "tried": tried(),
                "others": others(),
                "stayed": stayed,
                "left_over": left,
                "lost": notes.lost(),
            }),
        );
        drop(held);
        look(&client, &project).await;
        let swapped = eventually(LOOK, || real_links(&notes, &repo)).await;
        j.guard(
            "the next look swaps it",
            swapped && left_over(&repo).is_empty() && notes.lost().is_empty(),
            json!({ "swapped": swapped, "left_over": left_over(&repo), "lost": notes.lost() }),
        );
        let theirs = is_junction(&repo.join("thoughts/mine"));
        j.guard(
            "a junction of the person's own stays",
            theirs && elsewhere.join("mine.md").is_file(),
            json!({ "junction": theirs }),
        );

        j.step("junctions in a workstream with an open terminal");
        let (terminal, _, _events) = client
            .terminal_open_stream(id, 80, 24)
            .await
            .expect("open a terminal");
        as_junctions(&notes, &worktree);
        look(&client, &project).await;
        let waits = eventually(LOOK, || guarded(&worktree)).await
            && LINKS
                .iter()
                .all(|link| is_junction(&worktree.join("thoughts").join(link)));
        j.guard(
            "get their guards and aren't swapped",
            waits,
            json!({ "waits": waits }),
        );
        client.terminal_close(terminal).await.expect("close it");
        look(&client, &project).await;
        let swapped = eventually(LOOK, || real_links(&notes, &worktree)).await;
        j.guard(
            "are swapped once it is closed",
            swapped && notes.lost().is_empty(),
            json!({ "swapped": swapped, "lost": notes.lost() }),
        );
        j.finish();
    }

    async fn look(client: &RpcClient, project: &str) {
        client
            .run_backend_health(project.to_string())
            .await
            .expect("run_backend_health");
    }

    async fn notes_row(
        client: &RpcClient,
        project: &str,
        wanted: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = std::time::Instant::now() + LOOK;
        loop {
            let row = row_now(client, project).await;
            if wanted(&row) || std::time::Instant::now() > deadline {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn row_now(client: &RpcClient, project: &str) -> Value {
        let health = client.run_backend_health(project.to_string()).await;
        health
            .expect("run_backend_health")
            .checks
            .into_iter()
            .find(|check| check.id == "thoughts.symlinks")
            .map(|check| json!(check))
            .expect("the links' row")
    }

    fn says(row: &Value, why: &str) -> bool {
        row["detail"].as_str().is_some_and(|it| it.contains(why))
    }

    async fn said(
        j: &mut Journey,
        client: &RpcClient,
        project: &str,
        repo: &Path,
        notes: &Notes,
        why: &str,
    ) {
        let row = notes_row(client, project, |row| says(row, why)).await;
        j.guard("the project's settings say why", says(&row, why), row);
        let linked = LINKS
            .iter()
            .all(|link| is_junction(&repo.join("thoughts").join(link)));
        j.guard(
            "the links that are there stay",
            linked && notes.lost().is_empty(),
            json!({ "linked": linked, "lost": notes.lost() }),
        );
    }

    async fn cannot_create(
        j: &mut Journey,
        client: &RpcClient,
        sandbox: &Sandbox,
        project: &str,
        repo: &Path,
    ) {
        let request = Request::CreateWorkstream {
            project_path: project.to_string(),
            title: "Refused".into(),
            base: None,
            mode: WorktreeMode::Isolated,
            branch: None,
            branch_prefix: None,
        };
        let before = sandbox.worktrees(repo).len();
        let refused = j.call(client, request).await.err();
        let worktrees = sandbox.worktrees(repo).len();
        j.guard(
            "a new workstream is refused, and leaves no worktree",
            refused.as_ref().is_some_and(|e| e.code == REFUSED) && worktrees == before,
            json!({ "error": refused, "worktrees": worktrees }),
        );
    }

    fn commit_with(repo: &Path, path: &str) -> String {
        let repo = git2::Repository::open(repo).expect("open the project");
        let head = repo
            .head()
            .expect("HEAD")
            .peel_to_commit()
            .expect("a commit");
        let blob = repo.blob(b"from the branch\n").expect("write a file");
        let tree = git2::build::TreeUpdateBuilder::new()
            .upsert(path, blob, git2::FileMode::Blob)
            .create_updated(&repo, &head.tree().expect("its tree"))
            .and_then(|tree| repo.find_tree(tree))
            .expect("write a tree");
        let me = git2::Signature::now("e2e", "e2e@example.invalid").expect("a name");
        repo.commit(None, &me, &me, "old notes", &tree, &[&head])
            .expect("commit")
            .to_string()
    }

    fn take_guard_out(checkout: &Path) {
        std::fs::remove_dir_all(checkout.join("thoughts/.git")).expect("take the guard out");
    }

    fn named(rules: &str) -> String {
        let shown = rules.trim().replace('\u{feff}', "BOM ");
        format!("`{}`", shown.replace('\n', "`, `"))
    }

    fn link_by_hand(notes: &Notes, checkout: &Path) {
        std::fs::create_dir_all(checkout.join("thoughts")).expect("make the folder");
        for (link, folder) in LINKS.into_iter().zip(FOLDERS) {
            let link = checkout.join("thoughts").join(link);
            folder_link(notes.root.join(folder), link).expect("link the notes");
        }
    }

    fn only_junctions_left(checkout: &Path) -> bool {
        let thoughts = checkout.join("thoughts");
        LINKS.iter().all(|link| is_junction(&thoughts.join(link)))
            && !thoughts.join(".git").exists()
    }

    fn guarded(checkout: &Path) -> bool {
        checkout.join("thoughts/.git/index.lock").is_file()
    }

    fn link_times(checkout: &Path) -> Vec<std::time::SystemTime> {
        LINKS
            .iter()
            .map(|link| {
                let link = checkout.join("thoughts").join(link);
                let meta = link.symlink_metadata().expect("read a link");
                meta.created().expect("when it was made")
            })
            .collect()
    }

    fn real_links(notes: &Notes, checkout: &Path) -> bool {
        LINKS.into_iter().zip(FOLDERS).all(|(link, folder)| {
            let link = checkout.join("thoughts").join(link);
            let same = |path: &Path| dunce::canonicalize(path).ok();
            link.is_symlink()
                && !is_junction(&link)
                && same(&link).is_some()
                && same(&link) == same(&notes.root.join(folder))
        })
    }

    fn left_over(checkout: &Path) -> Vec<String> {
        std::fs::read_dir(checkout.join("thoughts"))
            .expect("read thoughts/")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".hyprlayer-"))
            .collect()
    }
}
