//! The GPUI workstream dialogs against the real server, driven by clicks and typing:
//! `CreateWorkstreamDialog` (branch list and search, type of work, base, where, a folder project,
//! a taken or vanished branch, an unreadable repository, a dirty checkout),
//! `RenameWorkstreamDialog`'s branch toggle, and the workstream menu's Repair thoughts links.
//! Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use gpui::{div, AnyView, App, AppContext as _, Context, IntoElement, Render, Window};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::tabs::kinds::{self, TabKind, TabPlace};
use hyprlayer_e2e::desktop::{mac, page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::rpc::WorkstreamView;

const SETTLE: Duration = Duration::from_secs(30);

/// A closing dialog unmounts on a frame drawn after its exit, and the test window draws only when
/// notified, so each poll asks for one as a display would.
fn closed(shell: &mut Shell, gone: impl Fn(&Value) -> bool) -> bool {
    let deadline = std::time::Instant::now() + SETTLE;
    std::iter::from_fn(|| {
        (std::time::Instant::now() < deadline).then(|| {
            shell.nav(|_, window, _| window.refresh());
            shell.wait(Duration::from_millis(100), &gone).0
        })
    })
    .any(|done| done)
}

/// The toast's words, without its countdown.
fn toast(d: &Value) -> Value {
    let t = &d["shell"]["toast"];
    json!({ "message": t["message"], "bad": t["bad"], "body": t["body"] })
}

fn form(d: &Value) -> &Value {
    &d["shell"]["createWorkstream"]
}

fn rename(d: &Value) -> &Value {
    &d["shell"]["renameWorkstream"]
}

fn ready(d: &Value) -> bool {
    form(d)["bases"] == json!("ready") && form(d)["prefixes"] == json!("ready")
}

fn primary(d: &Value) -> (String, String, bool) {
    let p = &form(d)["primary"];
    (
        p["id"].as_str().unwrap_or_default().to_string(),
        p["label"].as_str().unwrap_or_default().to_string(),
        p["enabled"] == json!(true),
    )
}

fn rows(d: &Value) -> Vec<String> {
    form(d)["rows"]
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(|r| r["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn detail<'a>(d: &'a Value, name: &str) -> &'a Value {
    form(d)["rows"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["name"] == json!(name)))
        .map_or(&Value::Null, |r| &r["detail"])
}

fn select_all() -> &'static str {
    if mac() {
        "cmd-a"
    } else {
        "ctrl-a"
    }
}

/// Clicks a field and replaces its text, as a user selecting all and typing would.
fn fill(shell: &mut Shell, id: &str, text: &str) -> bool {
    let clicked = shell.click(id);
    shell.key(select_all());
    shell.type_text(text);
    clicked
}

fn listed(io: &Io, client: &RpcClient) -> Vec<WorkstreamView> {
    io.handle()
        .block_on(client.list_all_workstreams())
        .unwrap_or_default()
}

fn row(io: &Io, client: &RpcClient, id: &str) -> Option<WorkstreamView> {
    listed(io, client).into_iter().find(|w| w.item.id == id)
}

fn mode(view: &WorkstreamView) -> Value {
    serde_json::to_value(view.item.worktree_mode).unwrap_or(Value::Null)
}

fn thoughts(view: &WorkstreamView) -> Value {
    serde_json::to_value(view.git.thoughts).unwrap_or(Value::Null)
}

fn route_ws(d: &Value) -> Option<String> {
    d["shell"]["route"]["workstream"]
        .as_str()
        .map(str::to_string)
}

/// Created and opened: the dialog is gone and the route names a workstream other than `before`.
fn opened_new(d: &Value, before: &[String]) -> bool {
    form(d).is_null()
        && page(d) == "workstream"
        && route_ws(d).is_some_and(|ws| !before.contains(&ws))
}

/// `wait`, drawing a frame per poll as the drive bridge's reads do: a closing dialog unmounts
/// only once its exit transition has drawn to the end.
fn drawn(shell: &mut Shell, done: impl Fn(&Value) -> bool) -> (bool, Value) {
    let deadline = std::time::Instant::now() + SETTLE;
    loop {
        shell.ask(json!({ "op": "ids" }));
        let (ok, d) = shell.wait(Duration::from_millis(100), &done);
        if ok || std::time::Instant::now() >= deadline {
            return (ok, d);
        }
    }
}

fn ids(io: &Io, client: &RpcClient) -> Vec<String> {
    listed(io, client).into_iter().map(|w| w.item.id).collect()
}

fn rev(sandbox: &Sandbox, repo: &Path, name: &str) -> String {
    sandbox.git(repo, &["rev-parse", name])
}

/// Re-reads the shell's workstream list: nothing on the server announces a link changing on disk.
fn reread(shell: &mut Shell) {
    shell.nav(|n, _, cx| n.workstreams.update(cx, |q, cx| q.invalidate(cx)));
}

/// Right-clicks `row` until its menu does (or does not) show `item`, closing it between tries.
fn menu_shows(shell: &mut Shell, row: &str, item: &str, want: bool) -> bool {
    let deadline = std::time::Instant::now() + SETTLE;
    loop {
        shell.right_click(row);
        let (open, d) = shell.wait(Duration::from_secs(2), |d| painted(d, "menu:rename"));
        if open && painted(&d, item) == want {
            return true;
        }
        shell.key("escape");
        shell.wait(Duration::from_secs(2), |d| !painted(d, "menu:rename"));
        if std::time::Instant::now() >= deadline {
            return false;
        }
    }
}

#[test]
fn gpui_workstream_dialogs() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_workstream_dialogs", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    // `develop` is a commit ahead, so a branch cut from it is told apart from one cut from main.
    sandbox.git(&repo, &["switch", "-q", "-c", "develop"]);
    std::fs::write(repo.join("CHANGELOG.md"), "# changes\n").expect("write a file");
    sandbox.git(&repo, &["add", "--all"]);
    sandbox.git(
        &repo,
        &["commit", "--quiet", "--message", "Start the changelog"],
    );
    sandbox.git(&repo, &["switch", "-q", "main"]);
    sandbox.git(&repo, &["branch", "topic"]);
    sandbox.git(&repo, &["branch", "doomed"]);
    // A local bare origin, so the dialog's fetch never leaves the sandbox; `shared-work` is remote-only.
    let bare = sandbox.home.join("remotes").join("demo.git");
    std::fs::create_dir_all(bare.parent().expect("remotes dir")).expect("create remotes");
    sandbox.git(
        &sandbox.home,
        &[
            "clone",
            "--quiet",
            "--bare",
            &repo.display().to_string(),
            &bare.display().to_string(),
        ],
    );
    sandbox.git(&bare, &["branch", "shared-work", "main"]);
    sandbox.git(
        &repo,
        &["remote", "add", "origin", &bare.display().to_string()],
    );
    sandbox.git(&repo, &["fetch", "--quiet", "origin"]);
    let notes = sandbox.home.join("notes");
    std::fs::create_dir_all(&notes).expect("create a plain folder");
    std::fs::write(notes.join("ideas.md"), "# ideas\n").expect("write a note");

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    j.alias(&project, "$DEMO");
    let folder = io
        .handle()
        .block_on(j.call(
            &client,
            Request::ImportLocalFolder {
                path: sandbox.as_given(&notes).display().to_string(),
                directory_name: None,
            },
        ))
        .map(|p| text(&p, "/path"))
        .expect("import_local_folder");
    j.alias(&folder, "$NOTES");
    let tidy = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Tidy docs"));
    let tidy_id = text(&tidy, "/item/id");
    let tidy_branch = text(&tidy, "/item/branch");
    j.alias(&tidy_branch, "$TIDY_BRANCH");

    let mut shell = Shell::open(&io, &sandbox);
    shell.cx.update(|cx| kinds::register("session", Blank, cx));
    shell.resize(1440.0, 1100.0);
    shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, "projects")
    });

    j.step("the create dialog opens on a new branch whose type and base follow the title");
    let demo_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &demo_row));
    shell.click(&demo_row);
    shell.wait(SETTLE, |d| page(d) == "board");
    let (_, chord) = shell.chord("ws.new");
    let (loaded, d) = shell.wait(SETTLE, |d| {
        ready(d)
            && form(d)["fetching"] == json!(false)
            && rows(d).contains(&"origin/shared-work".to_string())
    });
    j.guard(
        "ws.new opens the dialog with every part of a new branch painted",
        chord
            && loaded
            && [
                "create-title",
                "create-branch",
                "create-new-branch",
                "create-prefix",
                "create-base",
                "create-hint",
                "create-cancel",
                "create-submit",
            ]
            .iter()
            .all(|id| painted(&d, id))
            && !painted(&d, "create-where:worktree"),
        json!({ "painted": d["painted"].as_array().map(|p| p.iter().filter(|i| i.as_str().is_some_and(|i| i.starts_with("create-"))).cloned().collect::<Vec<_>>()) }),
    );
    j.guard(
        "the list has the local branches, then the remote-only one, each with Tauri's detail",
        rows(&d)
            == [
                "develop",
                "doomed",
                &tidy_branch,
                "main",
                "topic",
                "origin/shared-work",
            ]
            && *detail(&d, "main") == json!("active")
            && *detail(&d, &tidy_branch) == json!("workstream")
            && *detail(&d, "origin/shared-work") == json!("remote")
            && detail(&d, "develop").is_null(),
        json!({ "rows": form(&d)["rows"] }),
    );
    j.guard(
        "the base starts on the detected default, the type on General, and Create waits for a title",
        form(&d)["base"] == json!("origin/main")
            && form(&d)["prefix"].is_null()
            && form(&d)["preview"] == json!("hyprlayer/work-item-xxxx")
            && form(&d)["hint"]
                == json!("Creates a new branch named from your title, in a dedicated worktree.")
            && primary(&d) == ("create-submit".into(), "Create".into(), false),
        json!({ "base": form(&d)["base"], "prefix": form(&d)["prefix"], "preview": form(&d)["preview"], "hint": form(&d)["hint"], "primary": form(&d)["primary"] }),
    );
    shell.type_text("Fix the login crash");
    let d = shell.dump();
    j.guard(
        "the title takes focus on open, and its words suggest the Bug fix type",
        form(&d)["title"] == json!("Fix the login crash")
            && form(&d)["prefix"] == json!("fix/")
            && form(&d)["preview"] == json!("fix/fix-the-login-crash-xxxx")
            && primary(&d).2,
        json!({ "title": form(&d)["title"], "prefix": form(&d)["prefix"], "preview": form(&d)["preview"] }),
    );

    j.step("a chosen type and base make the branch");
    shell.click("create-prefix");
    let (listed_types, d) = shell.wait(SETTLE, |d| painted(d, "create-prefix:feat/"));
    j.guard(
        "Type of work lists General and the built-in types",
        listed_types
            && [
                "create-prefix:",
                "create-prefix:fix/",
                "create-prefix:hotfix/",
                "create-prefix:chore/",
                "create-prefix:docs/",
                "create-prefix:refactor/",
            ]
            .iter()
            .all(|id| painted(&d, id)),
        json!({}),
    );
    shell.click("create-prefix:feat/");
    shell.click("create-base");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "create-base:develop"));
    shell.key("escape");
    let (shut, d) = shell.wait(SETTLE, |d| !painted(d, "create-base:develop"));
    j.guard(
        "Escape closes the open Branched from list and keeps the dialog and its title",
        listed && shut && form(&d)["title"] == json!("Fix the login crash"),
        json!({ "title": form(&d)["title"] }),
    );
    shell.click("create-base");
    shell.wait(SETTLE, |d| painted(d, "create-base:develop"));
    shell.click("create-base:develop");
    let d = shell.dump();
    j.guard(
        "the picks replace the suggestion and the default",
        form(&d)["prefix"] == json!("feat/")
            && form(&d)["preview"] == json!("feat/fix-the-login-crash-xxxx")
            && form(&d)["base"] == json!("develop")
            && form(&d)["mode"] == json!("isolated"),
        json!({ "prefix": form(&d)["prefix"], "preview": form(&d)["preview"], "base": form(&d)["base"], "mode": form(&d)["mode"] }),
    );
    let before = ids(&io, &client);
    shell.click("create-submit");
    let (created, d) = drawn(&mut shell, |d| opened_new(d, &before));
    let login_id = route_ws(&d).unwrap_or_default();
    j.alias(&login_id, "$LOGIN");
    let login = row(&io, &client, &login_id);
    let login_branch = login
        .as_ref()
        .map(|w| w.item.branch.clone())
        .unwrap_or_default();
    j.alias(&login_branch, "$LOGIN_BRANCH");
    j.guard(
        "Create opens the workstream on feat/<slug> cut from develop",
        created
            && login_branch.starts_with("feat/fix-the-login-crash-")
            && login
                .as_ref()
                .is_some_and(|w| w.item.base_branch == "develop" && mode(w) == json!("isolated"))
            && rev(&sandbox, &repo, &login_branch) == rev(&sandbox, &repo, "develop"),
        json!({
            "branch": login_branch,
            "base": login.as_ref().map(|w| w.item.base_branch.clone()),
            "mode": login.as_ref().map(mode),
            "atDevelop": rev(&sandbox, &repo, &login_branch) == rev(&sandbox, &repo, "develop"),
        }),
    );

    j.step("searching ranks prefix matches first, and says when nothing matches");
    shell.chord("ws.new");
    shell.wait(SETTLE, |d| ready(d) && rows(d).contains(&login_branch));
    shell.click("create-branch");
    shell.type_text("o");
    let d = shell.dump();
    j.guard(
        "o: origin/shared-work starts with it, then the names containing it in list order",
        rows(&d)
            == [
                "origin/shared-work",
                "develop",
                "doomed",
                &login_branch,
                &tidy_branch,
                "topic",
            ]
            && painted(&d, "create-new-branch"),
        json!({ "rows": rows(&d) }),
    );
    fill(&mut shell, "create-branch", "zzz");
    let d = shell.dump();
    j.guard(
        "no match leaves New branch and Tauri's empty line",
        rows(&d).is_empty()
            && painted(&d, "create-new-branch")
            && painted(&d, "create-branch-empty")
            && form(&d)["empty"] == json!("No branches match “zzz”."),
        json!({ "rows": rows(&d), "empty": form(&d)["empty"] }),
    );

    j.step("picking an existing branch puts the workstream on it instead of a slug");
    fill(&mut shell, "create-branch", "top");
    shell.click("create-branch:topic");
    let d = shell.dump();
    j.guard(
        "an existing branch drops the type and base for Where, in a new worktree",
        form(&d)["pick"] == json!("topic")
            && !painted(&d, "create-prefix")
            && !painted(&d, "create-base")
            && painted(&d, "create-where:worktree")
            && painted(&d, "create-where:here")
            && form(&d)["place"] == json!("worktree")
            && form(&d)["mode"] == json!("existing")
            && form(&d)["hint"] == json!("Checks topic out into a dedicated worktree."),
        json!({ "pick": form(&d)["pick"], "place": form(&d)["place"], "mode": form(&d)["mode"], "hint": form(&d)["hint"] }),
    );
    fill(&mut shell, "create-title", "Topic work");
    let before = ids(&io, &client);
    shell.click("create-submit");
    let (created, d) = drawn(&mut shell, |d| opened_new(d, &before));
    let topic_id = route_ws(&d).unwrap_or_default();
    j.alias(&topic_id, "$TOPIC");
    let topic = row(&io, &client, &topic_id);
    j.guard(
        "the workstream runs on topic itself, checked out in its own worktree",
        created
            && topic.as_ref().is_some_and(|w| w.item.branch == "topic" && mode(w) == json!("existing")),
        json!({ "branch": topic.as_ref().map(|w| w.item.branch.clone()), "mode": topic.as_ref().map(mode) }),
    );

    j.step("a branch that already has a workstream offers it, and nothing is created");
    shell.click(&demo_row);
    shell.wait(SETTLE, |d| page(d) == "board");
    shell.chord("ws.new");
    shell.wait(SETTLE, |d| {
        ready(d) && rows(d).contains(&"topic".to_string())
    });
    shell.type_text("Again");
    fill(&mut shell, "create-branch", "topic");
    shell.click("create-branch:topic");
    let d = shell.dump();
    j.guard(
        "the owner card and Go to workstream replace Create",
        form(&d)["owner"] == json!(topic_id)
            && painted(&d, "create-worktree-card")
            && form(&d)["card"] == json!({ "title": "Already a workstream here", "detail": "Topic work" })
            && form(&d)["hint"] == json!("This branch already has a workstream. Nothing new is created.")
            && primary(&d) == ("create-go".into(), "Go to workstream".into(), true)
            && !painted(&d, "create-submit"),
        json!({ "owner": form(&d)["owner"], "card": form(&d)["card"], "hint": form(&d)["hint"], "primary": form(&d)["primary"] }),
    );
    let before = ids(&io, &client);
    shell.click("create-go");
    let (went, d) = shell.wait(SETTLE, |d| {
        form(d).is_null() && route_ws(d).as_deref() == Some(topic_id.as_str())
    });
    j.guard(
        "Go to workstream opens the owner and creates nothing",
        went && ids(&io, &client) == before,
        json!({ "route": d["shell"]["route"], "count": ids(&io, &client).len() }),
    );

    j.step("a branch deleted after the list loaded is refused, and the dialog stays open");
    shell.chord("ws.new");
    shell.wait(SETTLE, |d| ready(d) && painted(d, "create-branch:doomed"));
    shell.type_text("Doomed work");
    shell.click("create-branch:doomed");
    sandbox.git(&repo, &["branch", "-D", "doomed"]);
    let before = ids(&io, &client);
    shell.click("create-submit");
    let (refused, d) = shell.wait(SETTLE, |d| !form(d)["error"].is_null());
    j.guard(
        "the server's message shows in an ErrorNote under the form, and nothing is created",
        refused
            && painted(&d, "create-error")
            && form(&d)["error"]
                == json!({ "code": "invalid_branch", "message": "`doomed` is not a local or remote branch." })
            && form(&d)["pending"] == json!(false)
            && ids(&io, &client) == before,
        json!({ "error": form(&d)["error"], "pending": form(&d)["pending"] }),
    );
    let open = !form(&shell.dump()).is_null();
    shell.click("create-cancel");
    let gone = closed(&mut shell, |d| form(d).is_null());
    j.guard(
        "Cancel closes the open dialog",
        open && gone,
        json!({ "open": open, "closed": gone }),
    );

    j.step("a repository the server cannot read shows why");
    // The checkout watcher can hold the .git directory open on Windows.
    let head = repo.join(".git/HEAD");
    let away = repo.join(".git/HEAD-away");
    std::fs::rename(&head, &away).expect("hide HEAD");
    shell.chord("ws.new");
    let (failed, d) = shell.wait(SETTLE, |d| form(d)["bases"] == json!("failed"));
    j.guard(
        "the branch read fails into an ErrorNote, and New branch still offers itself",
        failed
            && painted(&d, "create-bases-error")
            && !form(&d)["basesError"].is_null()
            && painted(&d, "create-new-branch"),
        json!({ "bases": form(&d)["bases"], "error": form(&d)["basesError"] }),
    );
    shell.click("create-cancel");
    closed(&mut shell, |d| form(d).is_null());
    std::fs::rename(&away, &head).expect("restore HEAD");

    j.step("a dirty checkout stops a switch; Discard clears it and creates");
    std::fs::write(repo.join("README.md"), "# demo, edited\n").expect("edit a tracked file");
    shell.chord("ws.new");
    shell.wait(SETTLE, |d| ready(d) && painted(d, "create-branch:develop"));
    shell.type_text("Switch here");
    shell.click("create-branch:develop");
    shell.click("create-where:here");
    let d = shell.dump();
    j.guard(
        "My checkout switches in place",
        form(&d)["place"] == json!("here")
            && form(&d)["mode"] == json!("inplace")
            && form(&d)["hint"]
                == json!("Switches your checkout to develop. No worktree is created."),
        json!({ "place": form(&d)["place"], "mode": form(&d)["mode"], "hint": form(&d)["hint"] }),
    );
    let before = ids(&io, &client);
    shell.click("create-submit");
    let (stopped, d) = shell.wait(SETTLE, |d| !form(d)["dirty"].is_null());
    j.guard(
        "the uncommitted-work notice replaces the error, with Discard 1 change",
        stopped
            && painted(&d, "create-dirty")
            && !painted(&d, "create-error")
            && form(&d)["dirty"] == json!(1)
            && painted(&d, "create-discard")
            && form(&d)["discard"] == json!("Discard 1 change")
            && ids(&io, &client) == before,
        json!({ "dirty": form(&d)["dirty"], "discard": form(&d)["discard"] }),
    );
    shell.click("create-discard");
    shell.wait(SETTLE, |d| painted(d, "discard-confirm"));
    shell.click("discard-confirm");
    let (created, d) = drawn(&mut shell, |d| opened_new(d, &before));
    let here_id = route_ws(&d).unwrap_or_default();
    j.alias(&here_id, "$HERE");
    let here = row(&io, &client, &here_id);
    j.guard(
        "the change is discarded and the workstream runs in the checkout on develop",
        created
            && here
                .as_ref()
                .is_some_and(|w| w.item.branch == "develop" && mode(w) == json!("inplace"))
            && std::fs::read_to_string(repo.join("README.md"))
                .ok()
                .as_deref()
                == Some("# demo\n")
            && sandbox.git(&repo, &["branch", "--show-current"]) == "develop",
        json!({
            "branch": here.as_ref().map(|w| w.item.branch.clone()),
            "mode": here.as_ref().map(mode),
            "readme": std::fs::read_to_string(repo.join("README.md")).ok(),
            "head": sandbox.git(&repo, &["branch", "--show-current"]),
            "closed": created,
        }),
    );

    j.step("at 1180x620 with a long branch, Branched from's list scrolls to its last row, shows a thumb and stays inside the window");
    let long_branch = format!("release/{}", "a-branch-name-that-runs-long-".repeat(5));
    sandbox.git(&repo, &["branch", &long_branch, "main"]);
    shell.resize(1180.0, 620.0);
    shell.chord("ws.new");
    shell.wait(SETTLE, ready);
    shell.click("create-base");
    let long_pick = format!("create-base:{long_branch}");
    let (opened, d) = shell.wait(SETTLE, |d| {
        painted(d, &long_pick) && form(d)["menu"]["open"] == json!("create-base")
    });
    let list = |d: &Value| -> Option<[f32; 4]> {
        serde_json::from_value(form(d)["menu"]["bounds"].clone()).ok()
    };
    let inside =
        list(&d).is_some_and(|[left, _, right, _]| left >= 7.5 && right <= 1180.0 - 8.0 + 0.5);
    if let Some([left, top, right, bottom]) = list(&d) {
        let centre = gpui::point(
            gpui::px((left + right) / 2.0),
            gpui::px((top + bottom) / 2.0),
        );
        shell.scroll(centre, -200.0);
    }
    let d = shell.dump();
    let menu = &form(&d)["menu"];
    let at_end = menu["max"]
        .as_f64()
        .is_some_and(|m| m > 0.0 && menu["offset"].as_f64() == Some(m));
    let last = d["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str())
        .filter(|id| {
            id.starts_with("create-base:") && !id.ends_with(":scrollbar") && !id.ends_with(":list")
        })
        .filter_map(|id| shell.bounds_of(id).map(|b| f32::from(b.bottom())))
        .fold(f32::MIN, f32::max);
    let gap = list(&d).map(|[_, _, _, bottom]| bottom - last);
    let thumb = painted(&d, "create-base:scrollbar");
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, &long_pick));
    shell.key("escape");
    closed(&mut shell, |d| form(d).is_null());
    sandbox.git(&repo, &["branch", "-D", &long_branch]);
    shell.resize(1440.0, 1100.0);
    j.guard(
        // The tracked box sits inside the list's 1px border.
        "scrolled to the end, the last row sits Tauri's 4px padding above the list's bottom",
        opened && at_end && gap.is_some_and(|g| (g - 4.0).abs() <= 0.5),
        json!({ "atEnd": at_end, "gap": gap.map(|g| (g * 2.0).round() / 2.0) }),
    );
    j.guard(
        "the tall list paints its scrollbar thumb, and the long branch pulls it back 8px from the window's right edge",
        thumb && inside,
        json!({ "thumb": thumb, "inside": inside }),
    );

    j.step("a folder project shows no branch pickers and creates in the folder");
    let notes_row = format!("projects:{folder}");
    shell.click(&notes_row);
    shell.wait(SETTLE, |d| {
        page(d) == "board" && d["shell"]["route"]["project"] == json!(folder)
    });
    shell.chord("ws.new");
    let (open, d) = shell.wait(SETTLE, |d| form(d)["folder"] == json!(true));
    j.guard(
        "only the title, Tauri's folder hint and the buttons",
        open && painted(&d, "create-title")
            && [
                "create-branch",
                "create-new-branch",
                "create-prefix",
                "create-base",
                "create-where:here",
            ]
            .iter()
            .all(|id| !painted(&d, id))
            && form(&d)["hint"]
                == json!(
                    "Runs in the project folder. No branch, no worktree. Add as many as you like."
                ),
        json!({ "hint": form(&d)["hint"] }),
    );
    shell.type_text("Jot ideas");
    let before = ids(&io, &client);
    shell.click("create-submit");
    let (created, d) = drawn(&mut shell, |d| opened_new(d, &before));
    let jot = route_ws(&d).and_then(|id| row(&io, &client, &id));
    j.guard(
        "it runs in the folder itself, on no branch",
        created
            && jot.as_ref().is_some_and(|w| {
                mode(w) == json!("folder") && w.item.worktree_path == folder && w.item.branch.is_empty()
            }),
        json!({ "mode": jot.as_ref().map(mode), "path": jot.as_ref().map(|w| w.item.worktree_path.clone()) }),
    );

    j.step("rename offers the branch only when the title moves it");
    let login_row = format!("workstreams:{login_id}");
    shell.right_click(&login_row);
    shell.wait(SETTLE, |d| painted(d, "menu:rename"));
    shell.click("menu:rename");
    let (open, d) = shell.wait(SETTLE, |d| painted(d, "rename-title"));
    j.guard(
        "the menu's Rename opens the dialog on the title, with no branch row yet",
        open && rename(&d)["title"] == json!("Fix the login crash")
            && !painted(&d, "rename-branch-toggle"),
        json!({ "rename": rename(&d) }),
    );
    fill(&mut shell, "rename-title", "Fix the logout crash");
    let (offered, d) = shell.wait(SETTLE, |d| {
        rename(d)["checked"] == json!("Fix the logout crash") && painted(d, "rename-branch-toggle")
    });
    let renamed = rename(&d)["offered"]["branch"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&renamed, "$LOGOUT_BRANCH");
    j.guard(
        "a new slug offers the renamed branch, switched on",
        offered
            && renamed.starts_with("feat/fix-the-logout-crash-")
            && rename(&d)["offered"]["blocked"].is_null()
            && rename(&d)["on"] == json!(true),
        json!({ "offered": rename(&d)["offered"], "on": rename(&d)["on"] }),
    );
    shell.click("rename-submit");
    let done = closed(&mut shell, |d| rename(d).is_null());
    let after = row(&io, &client, &login_id);
    j.guard(
        "with the toggle on, the branch and the title both move",
        done && after
            .as_ref()
            .is_some_and(|w| w.item.title == "Fix the logout crash" && w.item.branch == renamed)
            && sandbox.branch_exists(&repo, &renamed)
            && !sandbox.branch_exists(&repo, &login_branch),
        json!({
            "title": after.as_ref().map(|w| w.item.title.clone()),
            "branch": after.as_ref().map(|w| w.item.branch.clone()),
            "oldGone": !sandbox.branch_exists(&repo, &login_branch),
        }),
    );

    j.step("a title with the same slug offers nothing; with the toggle off only the title moves");
    let tidy_row = format!("workstreams:{tidy_id}");
    shell.right_click(&tidy_row);
    shell.wait(SETTLE, |d| painted(d, "menu:rename"));
    shell.click("menu:rename");
    shell.wait(SETTLE, |d| painted(d, "rename-title"));
    fill(&mut shell, "rename-title", "Tidy  docs!");
    let (checked, d) = shell.wait(SETTLE, |d| rename(d)["checked"] == json!("Tidy  docs!"));
    j.guard(
        "the server finds nothing to rename, so no branch row shows",
        checked && rename(&d)["offered"].is_null() && !painted(&d, "rename-branch-toggle"),
        json!({ "offered": rename(&d)["offered"] }),
    );
    fill(&mut shell, "rename-title", "Tidy the docs");
    let (offered, _) = shell.wait(SETTLE, |d| {
        rename(d)["checked"] == json!("Tidy the docs") && painted(d, "rename-branch-toggle")
    });
    shell.click("rename-branch-toggle");
    let d = shell.dump();
    j.guard(
        "a click switches the branch rename off",
        offered && rename(&d)["on"] == json!(false),
        json!({ "on": rename(&d)["on"] }),
    );
    shell.click("rename-submit");
    let done = closed(&mut shell, |d| rename(d).is_null());
    let after = row(&io, &client, &tidy_id);
    j.guard(
        "the title changes and the branch stays",
        done && after.as_ref().is_some_and(|w| w.item.title == "Tidy the docs" && w.item.branch == tidy_branch)
            && sandbox.branch_exists(&repo, &tidy_branch),
        json!({ "title": after.as_ref().map(|w| w.item.title.clone()), "branch": after.as_ref().map(|w| w.item.branch.clone()) }),
    );

    j.step("a pushed branch's toggle is off and cannot be switched on");
    sandbox.git(
        &repo,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{tidy_branch}"),
            &tidy_branch,
        ],
    );
    shell.right_click(&tidy_row);
    shell.wait(SETTLE, |d| painted(d, "menu:rename"));
    shell.click("menu:rename");
    shell.wait(SETTLE, |d| painted(d, "rename-title"));
    fill(&mut shell, "rename-title", "Tidy docs again");
    let (blocked, d) = shell.wait(SETTLE, |d| {
        rename(d)["checked"] == json!("Tidy docs again") && painted(d, "rename-branch-toggle")
    });
    if let Some(branch) = rename(&d)["offered"]["branch"].as_str() {
        j.alias(branch, "$AGAIN_BRANCH");
    }
    shell.click("rename-branch-toggle");
    let d2 = shell.dump();
    j.guard(
        "blocked as pushed: off, disabled, and a click changes nothing",
        blocked
            && rename(&d)["offered"]["blocked"] == json!("pushed")
            && rename(&d)["on"] == json!(false)
            && rename(&d2)["on"] == json!(false),
        json!({ "offered": rename(&d)["offered"], "on": rename(&d2)["on"] }),
    );
    shell.click("rename-cancel");
    closed(&mut shell, |d| rename(d).is_null());

    j.step("Repair thoughts links shows only for broken links, repairs them, and says so");
    let login = row(&io, &client, &login_id);
    j.guard(
        "the new worktree's links are fine",
        login
            .as_ref()
            .is_some_and(|w| w.git.exists && thoughts(w) == json!("ok")),
        json!({ "thoughts": login.as_ref().map(thoughts) }),
    );
    let hidden = menu_shows(&mut shell, &login_row, "menu:repair-thoughts", false);
    j.guard(
        "the menu hides Repair while the links are fine",
        hidden,
        json!({ "hidden": hidden }),
    );
    shell.key("escape");
    let worktree = login
        .as_ref()
        .map(|w| Path::new(&w.item.worktree_path).to_path_buf())
        .unwrap_or_default();
    let shared = worktree.join("thoughts").join("shared");
    #[cfg(unix)]
    std::fs::remove_file(&shared).expect("remove the shared link");
    #[cfg(windows)]
    std::fs::remove_dir(&shared).expect("remove the shared link");
    reread(&mut shell);
    let shown = menu_shows(&mut shell, &login_row, "menu:repair-thoughts", true);
    let hinted = painted(&shell.dump(), "menu:repair-thoughts:hint");
    let broken = row(&io, &client, &login_id);
    j.guard(
        "with a link gone the menu offers Repair, with Tauri's hint",
        shown
            && hinted
            && broken
                .as_ref()
                .is_some_and(|w| thoughts(w) == json!("broken")),
        json!({ "thoughts": broken.as_ref().map(thoughts), "hint": hinted }),
    );
    shell.click("menu:repair-thoughts");
    let (toasted, d) = shell.wait(SETTLE, |d| {
        d["shell"]["toast"]["message"] == json!("Thoughts links repaired")
    });
    let fixed = row(&io, &client, &login_id);
    j.guard(
        "the link is back, the toast says so, and the server reads the links as fine",
        toasted
            && d["shell"]["toast"]["bad"] == json!(false)
            && d["shell"]["toast"]["body"] == json!(login.as_ref().map(|w| w.item.title.clone()))
            && std::fs::symlink_metadata(&shared).is_ok_and(|m| m.file_type().is_symlink())
            && fixed.as_ref().is_some_and(|w| thoughts(w) == json!("ok")),
        json!({ "toast": toast(&d), "thoughts": fixed.as_ref().map(thoughts) }),
    );
    let gone = menu_shows(&mut shell, &login_row, "menu:repair-thoughts", false);
    j.guard(
        "the menu hides Repair again",
        gone,
        json!({ "hidden": gone }),
    );
    shell.key("escape");

    j.step("a repair the server cannot make says it couldn't");
    let links = worktree.join("thoughts");
    std::fs::remove_dir_all(&links).expect("remove the thoughts links");
    std::fs::write(&links, "not a folder\n").expect("put a file where the links go");
    reread(&mut shell);
    let shown = menu_shows(&mut shell, &login_row, "menu:repair-thoughts", true);
    shell.click("menu:repair-thoughts");
    let (toasted, d) = shell.wait(SETTLE, |d| {
        d["shell"]["toast"]["message"] == json!("Couldn't repair thoughts links")
    });
    j.guard(
        "a file in the links' place fails the repair, and the toast is bad",
        shown
            && toasted
            && d["shell"]["toast"]["bad"] == json!(true)
            && d["shell"]["toast"]["body"]
                .as_str()
                .is_some_and(|b| !b.is_empty()),
        // The body is the OS's own error text, which differs by platform.
        json!({ "toast": { "message": d["shell"]["toast"]["message"], "bad": d["shell"]["toast"]["bad"] } }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Agent tabs stay inert: these dialogs never start a session.
impl TabKind for Blank {
    fn open(&self, _: &TabPlace, _: &mut Window, cx: &mut App) -> AnyView {
        cx.new(|_| Blank).into()
    }
}
