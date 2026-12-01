//! `AttachPrDialog` and the PR items of the sidebar's and the board card's menus through the GPUI
//! shell, against the stub `gh`: attach by number and by search, change, detach, the empty
//! answers, a failed attach, and Run until met… from a card. Needs `--features gpui`.

use std::path::Path;
use std::time::{Duration, Instant};

use hyprlayer_core::WorktreeMode;
use hyprlayer_desktop::features::plan;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{mac, page, Shell};
use hyprlayer_e2e::fake_gh::{self, set_pr, FakePr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::plans::{shared_thoughts, PLAN};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);

/// A freshly drawn frame, as the bridge's `ids` draws one first: a closed dialog or menu leaves
/// the last frame's ids behind until the next one draws.
struct Seen {
    dump: Value,
    ids: Vec<(String, f32)>,
}

impl Seen {
    fn has(&self, id: &str) -> bool {
        self.ids.iter().any(|(i, _)| i == id)
    }

    /// The open menu's items, top to bottom.
    fn menu(&self) -> Vec<String> {
        let mut items: Vec<&(String, f32)> = self
            .ids
            .iter()
            .filter(|(i, _)| i.starts_with("menu:"))
            .collect();
        items.sort_by(|a, b| a.1.total_cmp(&b.1));
        items.into_iter().map(|(i, _)| i.clone()).collect()
    }

    fn rows(&self) -> Vec<String> {
        self.ids
            .iter()
            .filter_map(|(i, _)| i.strip_prefix("attach-pr-row:"))
            .map(str::to_string)
            .collect()
    }

    /// The workstream's `pr_number` in the desktop's list, `None` while it is unlisted.
    fn pr(&self, id: &str) -> Option<Option<u64>> {
        self.dump["prs"].get(id).map(Value::as_u64)
    }
}

fn settle(shell: &mut Shell, within: Duration, done: impl Fn(&Seen) -> bool) -> (bool, Seen) {
    let deadline = Instant::now() + within;
    loop {
        let mut dump = shell.dump();
        let desktop = shell.desktop.clone();
        dump["prs"] = shell.cx.read(|cx| {
            let list = desktop.read(cx).workstreams.read(cx).current(cx).cloned();
            list.into_iter()
                .flatten()
                .map(|w| (w.item.id, json!(w.item.pr_number)))
                .collect()
        });
        let ids = shell.ask(json!({ "op": "ids" }))["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let y = e["bounds"]["y"].as_f64()? as f32;
                Some((e["id"].as_str()?.to_string(), y))
            })
            .collect();
        let seen = Seen { dump, ids };
        if done(&seen) || Instant::now() >= deadline {
            return (done(&seen), seen);
        }
        std::thread::sleep(Duration::from_millis(50));
        // The input's 250 ms debounce runs on the test's clock.
        shell.cx.executor().advance_clock(Duration::from_millis(50));
    }
}

fn until(shell: &mut Shell, done: impl Fn(&Seen) -> bool) -> (bool, Seen) {
    settle(shell, SETTLE, done)
}

/// Right-clicks `target` and waits for its menu to paint; the items top to bottom.
fn open_menu(shell: &mut Shell, target: &str) -> (bool, Vec<String>) {
    let clicked = shell.right_click(target);
    let (open, seen) = until(shell, |s| !s.menu().is_empty());
    (clicked && open, seen.menu())
}

/// Replaces the focused input's text, as select-all and typing over it does.
fn retype(shell: &mut Shell, text: &str) {
    shell.key(if mac() { "cmd-a" } else { "ctrl-a" });
    shell.type_text(text);
}

fn pr(number: u32, title: &'static str, head: &'static str) -> FakePr {
    FakePr {
        title: Some(title),
        head: Some(head),
        ..FakePr::new(number, "OPEN")
    }
}

fn searched(gh_state: &Path, query: &str) -> bool {
    std::fs::read_to_string(gh_state.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .any(|l| l.starts_with("pr list ") && l.contains(&format!("--search {query}")))
}

/// The open goal tab's request, parsed from its key.
fn goal_tab(dump: &Value) -> Option<Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .find(|t| t["kind"] == "goal")
        .and_then(|t| serde_json::from_str(t["key"].as_str()?).ok())
}

#[test]
fn gpui_attach_pr() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_attach_pr", &sandbox);
    let gh_state = sandbox.root.join("gh-state");
    std::fs::create_dir_all(&gh_state).expect("create the gh state dir");
    sandbox.stage_tool("gh", &fake_gh::script(&gh_state));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    set_pr(&gh_state, "7", &pr(7, "Fix the flaky login", "fix/login"));
    set_pr(&gh_state, "9", &pr(9, "Speed up the board", "perf/board"));
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Attach me"));
    let ws = text(&view, "/item/id");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let (row, project_row) = (format!("workstreams:{ws}"), format!("projects:{project}"));
    let (listed, _) = until(&mut shell, |s| s.has(&project_row));
    shell.click(&project_row);
    let (shown, _) = until(&mut shell, |s| s.has(&row));

    j.step("a workstream with no PR offers Attach PR… in its sidebar menu");
    let (open, items) = open_menu(&mut shell, &row);
    let d = shell.dump();
    j.guard(
        "Attach PR… follows Rename, with no Detach, and the right-click opens nothing",
        listed
            && shown
            && open
            && items
                == [
                    "menu:open",
                    "menu:pin",
                    "menu:rename",
                    "menu:attach-pr",
                    "menu:archive",
                ]
            && page(&d) == "board",
        json!({ "menu": items, "page": page(&d) }),
    );

    j.step("Attach PR… opens the dialog on its hint");
    shell.click("menu:attach-pr");
    let (open, seen) = until(&mut shell, |s| {
        s.has("attach-pr-input") && s.has("attach-pr-hint")
    });
    j.guard(
        "the dialog shows its input and the hint, and the menu is gone",
        open && seen.menu().is_empty(),
        json!({ "menu": seen.menu() }),
    );

    j.step("a number no PR has says so");
    shell.type_text("#404");
    let (missing, seen) = until(&mut shell, |s| s.has("attach-pr-missing"));
    j.guard(
        "No PR #404 found, and no row",
        missing && seen.rows().is_empty(),
        json!({ "rows": seen.rows() }),
    );

    j.step("Enter on a number attaches that PR and closes the dialog");
    retype(&mut shell, "#7");
    let (previewed, seen) = until(&mut shell, |s| s.rows() == ["7"]);
    j.guard(
        "#7 previews as its one row",
        previewed,
        json!({ "rows": seen.rows() }),
    );
    shell.key("enter");
    let (attached, seen) = until(&mut shell, |s| {
        !s.has("attach-pr-input") && s.pr(&ws) == Some(Some(7))
    });
    j.guard(
        "the dialog closes and the list carries PR 7",
        attached,
        json!({ "pr": seen.pr(&ws) }),
    );
    let (open, items) = open_menu(&mut shell, &row);
    j.guard(
        "the menu now offers Change PR… and Detach PR #7",
        open && items
            == [
                "menu:open",
                "menu:pin",
                "menu:rename",
                "menu:change-pr",
                "menu:detach-pr",
                "menu:archive",
            ],
        json!({ "menu": items }),
    );

    j.step("Change PR… finds a PR by title and attaches the picked row");
    shell.click("menu:change-pr");
    let (open, _) = until(&mut shell, |s| s.has("attach-pr-input"));
    shell.type_text("board");
    let (found, seen) = until(&mut shell, |s| s.rows() == ["9"]);
    j.guard(
        "the search lists only the matching open PR",
        open && found && searched(&gh_state, "board"),
        json!({ "rows": seen.rows(), "searched": searched(&gh_state, "board") }),
    );
    shell.click("attach-pr-row:9");
    let (changed, seen) = until(&mut shell, |s| {
        !s.has("attach-pr-input") && s.pr(&ws) == Some(Some(9))
    });
    j.guard(
        "the dialog closes and the list carries PR 9",
        changed,
        json!({ "pr": seen.pr(&ws) }),
    );

    j.step("a search nothing matches says so, and the close button closes");
    let (open, _) = open_menu(&mut shell, &row);
    shell.click("menu:change-pr");
    let (shown, _) = until(&mut shell, |s| s.has("attach-pr-input"));
    shell.type_text("nothing matches this");
    let (none, seen) = until(&mut shell, |s| s.has("attach-pr-none"));
    j.guard(
        "No open PRs found, and no row",
        open && shown && none && seen.rows().is_empty(),
        json!({ "rows": seen.rows() }),
    );
    shell.click("attach-pr-close");
    let (closed, seen) = until(&mut shell, |s| !s.has("attach-pr-input"));
    j.guard(
        "the dialog closes with PR 9 still attached",
        closed && seen.pr(&ws) == Some(Some(9)),
        json!({ "pr": seen.pr(&ws) }),
    );

    j.step("a failed attach shows its error and keeps the dialog open");
    let (open, _) = open_menu(&mut shell, &row);
    shell.click("menu:change-pr");
    let (shown, _) = until(&mut shell, |s| s.has("attach-pr-input"));
    shell.type_text("7");
    let (previewed, _) = until(&mut shell, |s| s.rows() == ["7"]);
    std::fs::write(gh_state.join("FAIL"), "").expect("make gh fail");
    shell.key("enter");
    let (failed, _) = until(&mut shell, |s| s.has("attach-pr-error"));
    // A closing dialog still paints for its exit animation, so read again after it would have ended.
    let (closed, seen) = settle(&mut shell, Duration::from_secs(1), |s| {
        !s.has("attach-pr-input")
    });
    j.guard(
        "the error shows, the dialog and its row stay, and PR 9 stays attached",
        open && shown
            && previewed
            && failed
            && !closed
            && seen.has("attach-pr-input")
            && seen.rows() == ["7"]
            && seen.pr(&ws) == Some(Some(9)),
        json!({ "rows": seen.rows(), "pr": seen.pr(&ws) }),
    );
    shell.click("attach-pr-error-dismiss");
    let (dismissed, _) = until(&mut shell, |s| !s.has("attach-pr-error"));
    std::fs::remove_file(gh_state.join("FAIL")).expect("let gh succeed");
    shell.key("escape");
    let (closed, _) = until(&mut shell, |s| !s.has("attach-pr-input"));
    j.guard(
        "dismiss clears the error and Escape closes the dialog",
        failed && dismissed && closed,
        json!({}),
    );

    j.step("Detach PR #9 clears the PR");
    let (open, _) = open_menu(&mut shell, &row);
    shell.click("menu:detach-pr");
    let (detached, seen) = until(&mut shell, |s| s.pr(&ws) == Some(None));
    let (reopened, items) = open_menu(&mut shell, &row);
    j.guard(
        "the list drops the PR and the menu offers Attach PR… again",
        open && detached
            && reopened
            && items.contains(&"menu:attach-pr".to_string())
            && !items.contains(&"menu:detach-pr".to_string()),
        json!({ "pr": seen.pr(&ws), "menu": items }),
    );
    shell.key("escape");

    j.step("the board card's menu has the PR items, and Run until met… once a plan is open");
    let card = format!("card:{ws}");
    let (board, _) = until(&mut shell, |s| {
        page(&s.dump) == "board" && s.has(&card) && s.menu().is_empty()
    });
    let (open, items) = open_menu(&mut shell, &card);
    j.guard(
        "Attach PR… alone, with no plan open",
        board && open && items == ["menu:attach-pr"],
        json!({ "menu": items }),
    );
    shell.click("menu:attach-pr");
    until(&mut shell, |s| s.has("attach-pr-input"));
    shell.type_text("#7");
    until(&mut shell, |s| s.rows() == ["7"]);
    shell.key("enter");
    let (attached, seen) = until(&mut shell, |s| {
        !s.has("attach-pr-input") && s.pr(&ws) == Some(Some(7))
    });
    let (open, items) = open_menu(&mut shell, &card);
    j.guard(
        "the card's dialog attaches #7, and its menu then offers Change and Detach",
        attached && open && items == ["menu:change-pr", "menu:detach-pr"],
        json!({ "pr": seen.pr(&ws), "menu": items }),
    );
    shell.key("escape");
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let plan_path = shared.join("plans").join("2026-01-01-attach.md");
    std::fs::create_dir_all(plan_path.parent().expect("plans dir")).expect("make plans dir");
    std::fs::write(&plan_path, PLAN).expect("write a plan");
    let plan_path = plan_path.display().to_string();
    j.alias(&plan_path, "$PLAN");
    let (path, id) = (plan_path.clone(), ws.clone());
    shell.nav(move |n, _, cx| {
        n.tabs(&id).open(plan::tab(&path));
        n.save();
        cx.notify();
    });
    let (open, items) = open_menu(&mut shell, &card);
    j.guard(
        "an open plan adds Run until met…",
        open && items == ["menu:change-pr", "menu:detach-pr", "menu:run-until-met"],
        json!({ "menu": items }),
    );
    shell.click("menu:run-until-met");
    let (sheet, seen) = until(&mut shell, |s| {
        s.dump["shell"]["route"]["workstream"] == json!(ws) && goal_tab(&s.dump).is_some()
    });
    let goal = goal_tab(&seen.dump);
    let wanted = json!({ "kind": "new_session", "stage": "implement", "attached": [plan_path] });
    j.guard(
        "it opens the goal sheet from the plan, in a new implement session carrying it",
        sheet
            && goal.as_ref().is_some_and(|g| {
                g["source"] == "plan" && g["plan"] == json!(plan_path) && g["target"] == wanted
            }),
        json!({ "goal": goal }),
    );

    j.step("a folder workstream's menu has no PR items, and a folder board's cards no menu");
    let folder = sandbox.home.join("notes");
    std::fs::create_dir_all(&folder).expect("create a plain folder");
    let folder_path = folder.display().to_string();
    j.alias(&folder_path, "$FOLDER");
    let notes = io.handle().block_on(async {
        j.call(
            &client,
            Request::ImportLocalFolder {
                path: folder_path.clone(),
                directory_name: None,
            },
        )
        .await
        .expect("import_local_folder");
        j.call(
            &client,
            Request::CreateWorkstream {
                project_path: folder_path.clone(),
                title: "Notes".into(),
                base: None,
                mode: WorktreeMode::Folder,
                branch: None,
                branch_prefix: None,
            },
        )
        .await
        .expect("create_workstream")
    });
    let notes = text(&notes, "/item/id");
    j.alias(&notes, "$NOTES_WS");
    let folder_row = format!("projects:{folder_path}");
    until(&mut shell, |s| s.has(&folder_row));
    shell.click(&folder_row);
    let (notes_row, notes_card) = (format!("workstreams:{notes}"), format!("card:{notes}"));
    let (listed, _) = until(&mut shell, |s| s.has(&notes_row) && s.has(&notes_card));
    let (open, items) = open_menu(&mut shell, &notes_row);
    j.guard(
        "the sidebar menu has no Attach PR…",
        listed && open && items == ["menu:open", "menu:pin", "menu:rename", "menu:archive"],
        json!({ "menu": items }),
    );
    shell.key("escape");
    let (closed, _) = until(&mut shell, |s| s.menu().is_empty());
    shell.right_click(&notes_card);
    let (opened, seen) = settle(&mut shell, Duration::from_secs(2), |s| !s.menu().is_empty());
    j.guard(
        "a right-click on its card opens no menu",
        closed && !opened,
        json!({ "menu": seen.menu() }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
