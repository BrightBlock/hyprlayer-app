use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::plans::shared_thoughts;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};

const SETTLE: Duration = Duration::from_secs(30);

fn sync(dump: &Value) -> &Value {
    &dump["shell"]["library"]["sync"]
}

fn status_sync(dump: &Value) -> &Value {
    &dump["shell"]["library"]["statusSync"]
}

/// What every guard records; no paths, SHAs, CLI output, or the flash's timing-dependent tone.
fn shown(s: &Value) -> Value {
    json!({
        "hidden": s["hidden"], "syncing": s["syncing"], "label": s["label"],
        "pending": s["pending"], "noRemote": s["noRemote"],
    })
}

fn head(sandbox: &Sandbox, dir: &Path) -> String {
    sandbox.git(dir, &["rev-parse", "HEAD"])
}

/// Holds a push while `gate` exists.
fn hook(remote: &Path, gate: &Path) {
    let script = format!(
        "#!/bin/sh\nwhile [ -f '{}' ]; do sleep 0.1; done\nexit 0\n",
        gate.display()
    );
    let path = remote.join("hooks").join("pre-receive");
    hyprlayer_core::process::write_executable(&path, script).expect("write the pre-receive hook");
}

const REFUSAL: &str = "policy: the thoughts remote is frozen";

fn refuse(remote: &Path) {
    let script = format!("#!/bin/sh\necho '{REFUSAL}' >&2\nexit 1\n");
    let path = remote.join("hooks").join("pre-receive");
    hyprlayer_core::process::write_executable(&path, script).expect("write the refusing hook");
}

fn note(dir: &Path, name: &str) {
    std::fs::write(
        dir.join(format!("{name}.md")),
        format!("---\ntitle: {name}\ntype: note\nstatus: draft\n---\n\nBody.\n"),
    )
    .expect("write a note");
}

#[test]
fn gpui_thoughts_sync() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_thoughts_sync", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let notes = shared.join("notes");
    std::fs::create_dir_all(&notes).expect("create the notes dir");
    let thoughts = PathBuf::from(sandbox.git(&shared, &["rev-parse", "--show-toplevel"]));
    let remote = sandbox.root.join("thoughts-remote.git");
    let gate = sandbox.root.join("hold-push");
    sandbox.git(
        &sandbox.root,
        &["init", "--quiet", "--bare", &remote.display().to_string()],
    );
    hook(&remote, &gate);
    sandbox.git(&thoughts, &["add", "--all"]);
    sandbox.git(
        &thoughts,
        &["commit", "--quiet", "--allow-empty", "--message", "seed"],
    );
    sandbox.git(
        &thoughts,
        &["remote", "add", "origin", &remote.display().to_string()],
    );
    sandbox.git(
        &thoughts,
        &["push", "--quiet", "--set-upstream", "origin", "HEAD"],
    );
    note(&notes, "arrival");
    let folder = sandbox.home.join("notes");
    std::fs::create_dir_all(&folder).expect("create a plain folder");
    let folder_project = io.handle().block_on(async {
        let imported = j
            .call(
                &client,
                Request::ImportLocalFolder {
                    path: folder.display().to_string(),
                    directory_name: None,
                },
            )
            .await
            .expect("import_local_folder");
        text(&imported, "/path")
    });
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 900.0);

    j.step("arriving on the Library syncs the thoughts repo");
    shell.wait(SETTLE, |d| painted(d, "rail-library"));
    shell.click("rail-library");
    let (synced, d) = shell.wait(SETTLE, |d| {
        sync(d)["status"]["dirty"] == json!(0) && sync(d)["status"]["ahead"] == json!(0)
    });
    let pushed = head(&sandbox, &thoughts) == head(&sandbox, &remote);
    j.guard(
        "the arrival's sync commits the new note and pushes it to the remote",
        synced && pushed && sync(&d)["hidden"] == json!(false),
        json!({ "sync": shown(sync(&d)), "pushed": pushed }),
    );
    j.guard(
        "the button then reads synced, with nothing pending",
        sync(&d)["label"] == json!("thoughts synced")
            && sync(&d)["pending"] == json!(false)
            && sync(&d)["noRemote"] == json!(false),
        json!({ "sync": shown(sync(&d)) }),
    );

    j.step("within the cooldown a return visit leaves new work pending");
    let project_row = format!("projects:{project}");
    shell.click(&project_row);
    shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("board"));
    note(&notes, "pending");
    shell.click("rail-library");
    let (pending, d) = shell.wait(SETTLE, |d| sync(d)["pending"] == json!(true));
    j.guard(
        "the new note shows as one unsynced change, and no second sync ran",
        pending
            && sync(&d)["label"] == json!("1 unsynced")
            && sync(&d)["title"] == json!("1 local change to push. Click to sync")
            && sync(&d)["syncing"] == json!(false),
        json!({ "sync": shown(sync(&d)), "title": sync(&d)["title"] }),
    );

    j.step("a sync held at the remote shows as syncing, then lands");
    std::fs::write(&gate, "").expect("hold pushes");
    shell.nav(|n, _, cx| {
        let page = n.library.page.clone().expect("the Library page");
        let sync = page.read(cx).sync.clone();
        sync.update(cx, |s, cx| s.sync_now(cx));
    });
    let (held, d) = shell.wait(SETTLE, |d| sync(d)["syncing"] == json!(true));
    j.guard(
        "while the push is held the button spins and says so",
        held && sync(&d)["label"] == json!("syncing thoughts")
            && sync(&d)["title"] == json!("Syncing thoughts…")
            && sync(&d)["pending"] == json!(false),
        json!({ "sync": shown(sync(&d)) }),
    );
    std::fs::remove_file(&gate).expect("release pushes");
    let (landed, d) = shell.wait(SETTLE, |d| {
        sync(d)["syncing"] == json!(false) && sync(d)["flash"] == json!(true)
    });
    let pushed = head(&sandbox, &thoughts) == head(&sandbox, &remote);
    j.guard(
        "the released push lands: the flash says synced in the ok tone",
        landed
            && pushed
            && sync(&d)["label"] == json!("thoughts synced")
            && sync(&d)["tone"] == json!("ok"),
        json!({ "sync": shown(sync(&d)), "tone": sync(&d)["tone"], "pushed": pushed }),
    );
    let (faded, d) = shell.wait(SETTLE, |d| sync(d)["flash"] == json!(false));
    j.guard(
        "the flash fades back to the dim tone",
        faded && sync(&d)["tone"] == json!("dim") && sync(&d)["status"]["dirty"] == json!(0),
        json!({ "sync": shown(sync(&d)), "tone": sync(&d)["tone"] }),
    );

    j.step("a locked index shows the failure");
    let lock = PathBuf::from(sandbox.git(&thoughts, &["rev-parse", "--absolute-git-dir"]))
        .join("index.lock");
    note(&notes, "locked");
    std::fs::write(&lock, "").expect("lock the index");
    shell.nav(|n, _, cx| {
        let sync = n
            .library
            .page
            .clone()
            .expect("the page")
            .read(cx)
            .sync
            .clone();
        sync.update(cx, |s, cx| s.sync_now(cx));
    });
    let (failed, d) = shell.wait(SETTLE, |d| sync(d)["tone"] == json!("bad"));
    let message = sync(&d)["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.guard(
        "the button turns red, says sync failed, and keeps the CLI's reason",
        failed
            && sync(&d)["label"] == json!("sync failed")
            && sync(&d)["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("Thoughts sync failed: "))
            && !message.is_empty(),
        json!({ "sync": shown(sync(&d)), "tone": sync(&d)["tone"], "reason": !message.is_empty() }),
    );
    std::fs::remove_file(&lock).expect("unlock the index");

    j.step("with no git identity the failure says what to set");
    let gitconfig = sandbox.home.join(".gitconfig");
    let identity = std::fs::read_to_string(&gitconfig).expect("read .gitconfig");
    let nameless = identity
        .lines()
        .filter(|line| !line.trim_start().starts_with("name ="))
        .fold(String::new(), |text, line| text + line + "\n");
    std::fs::write(&gitconfig, nameless).expect("drop the git name");
    shell.nav(|n, _, cx| {
        let page = n.library.page.clone().expect("the page");
        let sync = page.read(cx).sync.clone();
        sync.update(cx, |s, cx| s.sync_now(cx));
    });
    let (told, d) = shell.wait(SETTLE, |d| {
        let error = &sync(d)["error"];
        error["message"]
            .as_str()
            .is_some_and(|m| m.contains("`user.name`"))
    });
    std::fs::write(&gitconfig, identity).expect("put the git name back");
    j.guard(
        "the reason names the missing setting and the commands that set it",
        told,
        json!({ "error": sync(&d)["error"] }),
    );

    j.step("leaving the Library stops its own sync");
    shell.click(&project_row);
    shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("board"));
    let (stopped, d) = shell.wait(SETTLE, |d| sync(d)["path"].is_null());
    j.guard(
        "off the page its form follows nothing, so no recovered read can auto-sync it",
        stopped && sync(&d)["hidden"] == json!(true),
        json!({ "sync": shown(sync(&d)), "following": !sync(&d)["path"].is_null() }),
    );

    j.step("the Library tile's status follows the shown project");
    let (shown_status, d) = shell.wait(SETTLE, |d| status_sync(d)["hidden"] == json!(false));
    j.guard(
        "on a git project the tile follows the repo's status",
        shown_status
            && status_sync(&d)["hidden"] == json!(false)
            && status_sync(&d)["status"]["hasRemote"] == json!(true),
        json!({ "shown": shown_status, "hidden": status_sync(&d)["hidden"], "hasRemote": status_sync(&d)["status"]["hasRemote"] }),
    );

    let folder_row = format!("projects:{folder_project}");
    shell.wait(SETTLE, |d| painted(d, &folder_row));
    shell.click(&folder_row);
    shell.wait(SETTLE, |d| d["shell"]["route"]["page"] == json!("board"));
    let (hidden, d) = shell.wait(SETTLE, |d| status_sync(d)["hidden"] == json!(true));
    j.guard(
        "on a folder project it hides, so the tile shows no badge",
        hidden,
        json!({ "status": shown(status_sync(&d)), "page": d["shell"]["route"]["page"] }),
    );

    j.step("a push the remote refuses turns the Library icon red with the remote's message");
    shell.click(&project_row);
    shell.wait(SETTLE, |d| status_sync(d)["hidden"] == json!(false));
    refuse(&remote);
    note(&notes, "refused");
    shell.hover("rail-library");
    shell.wait(SETTLE, |d| painted(d, "rail-library-sync-now"));
    shell.click("rail-library-sync-now");
    let (refused, d) = shell.wait(SETTLE, |d| {
        status_sync(d)["syncing"] == json!(false)
            && status_sync(d)["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains(REFUSAL))
    });
    let pushed = head(&sandbox, &thoughts) == head(&sandbox, &remote);
    j.guard(
        "the sync fails red with the hook's message, the remote's refusal as the remedy, and the icon's badge",
        refused
            && !pushed
            && status_sync(&d)["tone"] == json!("bad")
            && status_sync(&d)["label"] == json!("sync failed")
            && status_sync(&d)["error"]["remedy"]
                .as_str()
                .is_some_and(|r| r.contains("refused the push"))
            && painted(&d, "rail-library-sync"),
        json!({
            "sync": shown(status_sync(&d)), "tone": status_sync(&d)["tone"], "pushed": pushed,
            "hookMessage": refused, "remedy": status_sync(&d)["error"]["remedy"],
            "badge": painted(&d, "rail-library-sync"),
        }),
    );
    let (open, _) = shell.wait(SETTLE, |d| {
        painted(d, "rail-library-card") && painted(d, "rail-library-sync-now")
    });
    j.guard(
        "the Library icon's card stays open on the failure and offers a retry",
        open,
        json!({ "card": open }),
    );

    j.step("the Library page shows the same failure on arrival, without syncing");
    let message = status_sync(&d)["error"].clone();
    shell.hover("board-blank-lede");
    shell.click("rail-library");
    let (arrived, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("library") && sync(d)["tone"] == json!("bad")
    });
    j.guard(
        "the page's button reads sync failed with the icon's message and remedy",
        arrived
            && sync(&d)["label"] == json!("sync failed")
            && sync(&d)["syncing"] == json!(false)
            && sync(&d)["error"] == message,
        json!({ "sync": shown(sync(&d)), "tone": sync(&d)["tone"], "same": sync(&d)["error"] == message }),
    );
    shell.hover("library-sync");
    let (open, _) = shell.wait(SETTLE, |d| {
        painted(d, "library-sync-card") && painted(d, "library-sync-retry")
    });
    j.guard(
        "hovering it opens the failure card with a retry",
        open,
        json!({ "card": open }),
    );

    j.step("a retry that lands clears the failure on both surfaces");
    std::fs::remove_file(remote.join("hooks").join("pre-receive")).expect("stop refusing pushes");
    shell.click("library-sync-retry");
    let (cleared, d) = shell.wait(SETTLE, |d| {
        sync(d)["syncing"] == json!(false) && sync(d)["error"].is_null()
    });
    let pushed = head(&sandbox, &thoughts) == head(&sandbox, &remote);
    j.guard(
        "the page's button clears and the note reaches the remote",
        cleared && pushed && sync(&d)["tone"] != json!("bad"),
        json!({ "cleared": cleared, "pushed": pushed, "red": sync(&d)["tone"] == json!("bad") }),
    );
    shell.click(&project_row);
    let (shown_again, d) = shell.wait(SETTLE, |d| status_sync(d)["hidden"] == json!(false));
    j.guard(
        "back on the project the icon's form has no failure either",
        shown_again
            && status_sync(&d)["error"].is_null()
            && status_sync(&d)["label"] != json!("sync failed"),
        json!({ "error": status_sync(&d)["error"], "label": status_sync(&d)["label"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
