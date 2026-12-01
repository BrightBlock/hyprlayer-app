//! `worktree_files` through the GPUI changes sidebar: an outside edit listed, stage and unstage
//! by clicks, discard behind its confirm, a diff tab painting what an independent diff of the
//! server's sides gives in both modes and refusing a large or binary file, a file tab's save and
//! conflict, a commit's file diff, the sidebar chord, and `ws.commit` starting one commit session
//! however often it is pressed. Needs `--features gpui`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use gpui::{
    AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PlatformInput,
};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{mac, page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::diff::{diff, row_json, split_json};
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);

fn changes(dump: &Value) -> &Value {
    &dump["shell"]["changes"]
}

fn listed(dump: &Value, side: &str) -> Vec<String> {
    changes(dump)[side]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// The server's status rows, as the sidebar's dump names them.
fn server_rows(io: &Io, client: &RpcClient, ws: &str) -> (Vec<String>, Vec<String>) {
    let status = io
        .handle()
        .block_on(client.worktree_git_status(ws.to_string()))
        .expect("worktree_git_status");
    let rows = |entries: &[hyprlayer_core::gitops::GitFileEntry]| {
        entries
            .iter()
            .map(|e| match &e.old_path {
                Some(old) => format!("{}:{}<-{old}", e.change, e.path),
                None => format!("{}:{}", e.change, e.path),
            })
            .collect()
    };
    (rows(&status.unstaged), rows(&status.staged))
}

/// The focused pane's active tab as (kind, title, its view's dump).
fn active(dump: &Value) -> (String, String, Value) {
    let tabs = &dump["shell"]["tabs"];
    let focused = tabs["focused"].as_u64();
    tabs["panes"]
        .as_array()
        .and_then(|p| p.iter().find(|p| p["id"].as_u64() == focused))
        .and_then(|p| {
            let id = p["active"].as_u64();
            p["tabs"]
                .as_array()?
                .iter()
                .find(|t| t["id"].as_u64() == id)
        })
        .map(|t| {
            (
                t["kind"].as_str().unwrap_or_default().to_string(),
                t["title"].as_str().unwrap_or_default().to_string(),
                t["view"].clone(),
            )
        })
        .unwrap_or_default()
}

fn view_of(dump: &Value, kind: &str) -> Value {
    match active(dump) {
        (k, _, view) if k == kind => view,
        _ => Value::Null,
    }
}

/// What an independent diff of the sides gives, row for row, with nothing expanded.
fn expected(sides: &Value, split: bool) -> Vec<Value> {
    let d = diff(&text(sides, "/original"), &text(sides, "/modified"));
    let none = BTreeSet::new();
    if split {
        d.split(&none)
            .iter()
            .enumerate()
            .map(|(ix, r)| split_json(ix, r))
            .collect()
    } else {
        d.unified(&none)
            .iter()
            .enumerate()
            .map(|(ix, r)| row_json(ix, r))
            .collect()
    }
}

fn painted_rows(diff_tab: &Value) -> Vec<Value> {
    diff_tab["view"]["painted"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn save_chord() -> &'static str {
    if mac() {
        "cmd-s"
    } else {
        "ctrl-s"
    }
}

fn end_chord() -> &'static str {
    if mac() {
        "cmd-down"
    } else {
        "ctrl-end"
    }
}

fn type_at_end(shell: &mut Shell, typed: &str) {
    shell.click("editor-text");
    shell.key(end_chord());
    shell.type_text(typed);
}

/// The drive bridge only left-clicks; a row's menu opens on a right press.
fn right_click(shell: &mut Shell, id: &str) -> bool {
    shell.cx.run_until_parked();
    let Some(bounds) = shell.cx.read(|cx| Tracker::find(cx, id)) else {
        return false;
    };
    let position = bounds.center();
    let modifiers = Modifiers::default();
    let window = shell.window.into();
    let moved = shell.cx.update_window(window, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers,
            }),
            cx,
        );
    });
    shell.cx.run_until_parked();
    let pressed = shell.cx.update_window(window, |_, window, cx| {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Right,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Right,
                position,
                modifiers,
                click_count: 1,
            }),
            cx,
        );
    });
    shell.cx.run_until_parked();
    moved.is_ok() && pressed.is_ok()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Two writes inside one millisecond share an mtime.
fn distinct_mtime() {
    std::thread::sleep(Duration::from_millis(20));
}

#[test]
fn gpui_worktree() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_worktree", &sandbox);
    #[cfg(unix)]
    let _claude = sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::SESSION_LIFECYCLE);
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            ("src/keep.rs", "fn keep() {}\n"),
            ("src/edit.rs", "fn edit() {}\n"),
        ],
    );
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Tree work"));
    let ws = text(&view, "/item/id");
    let worktree = Path::new(&text(&view, "/item/worktreePath")).to_path_buf();
    let edit = worktree.join("src").join("edit.rs");
    let keep = worktree.join("src").join("keep.rs");

    j.step("the sidebar lists an outside edit as the server sees it");
    let mut shell = Shell::open(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, &format!("projects:{project}")));
    shell.click(&format!("projects:{project}"));
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (clean, d) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && changes(d)["unstaged"] == json!([]) && painted(d, "changes")
    });
    j.guard(
        "the workstream opens with its sidebar and nothing changed",
        clean && listed(&d, "staged").is_empty() && painted(&d, "changes-pane:changes"),
        json!({ "pane": changes(&d)["pane"] }),
    );
    std::fs::write(&edit, "fn edit() { changed() }\nfn added() {}\n").expect("edit the file");
    let (seen, d) = shell.wait(SETTLE, |d| {
        listed(d, "unstaged") == ["modified:src/edit.rs"] && painted(d, "change:u:src/edit.rs")
    });
    let (unstaged, staged) = server_rows(&io, &client, &ws);
    j.guard(
        "the watcher's change re-reads the status, and the rows match the server's",
        seen && listed(&d, "unstaged") == unstaged && listed(&d, "staged") == staged,
        json!({ "unstaged": listed(&d, "unstaged"), "staged": listed(&d, "staged") }),
    );

    j.step("stage, then unstage, by clicking a row's button");
    shell.click("change-toggle:u:src/edit.rs");
    let (moved, d) = shell.wait(SETTLE, |d| {
        listed(d, "staged") == ["modified:src/edit.rs"] && listed(d, "unstaged").is_empty()
    });
    let (_, staged) = server_rows(&io, &client, &ws);
    j.guard(
        "the stage button moves it to Staged, on the server too, and opens no diff",
        moved && staged == ["modified:src/edit.rs"] && active(&d).0 == "session",
        json!({ "staged": staged, "tab": active(&d).0 }),
    );
    shell.click("change-toggle:s:src/edit.rs");
    let (back, _) = shell.wait(SETTLE, |d| {
        listed(d, "unstaged") == ["modified:src/edit.rs"] && listed(d, "staged").is_empty()
    });
    let (unstaged, staged) = server_rows(&io, &client, &ws);
    j.guard(
        "the unstage button moves it back",
        back && unstaged == ["modified:src/edit.rs"] && staged.is_empty(),
        json!({ "unstaged": unstaged }),
    );

    j.step("discard asks first: Cancel keeps the edit, Discard restores the file");
    let menu = right_click(&mut shell, "change:u:src/edit.rs");
    let (offered, _) = shell.wait(SETTLE, |d| painted(d, "change-menu:discard"));
    shell.click("change-menu:discard");
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "discard-confirm"));
    shell.click("discard-cancel");
    let (closed, d) = shell.wait(SETTLE, |d| !painted(d, "discard-confirm"));
    j.guard(
        "the row's menu offers Discard, which opens the confirm, and Cancel leaves the file",
        menu && offered
            && asked
            && closed
            && read(&edit).contains("changed()")
            && listed(&d, "unstaged") == ["modified:src/edit.rs"],
        json!({ "menu": offered, "confirm": asked }),
    );
    right_click(&mut shell, "change:u:src/edit.rs");
    shell.wait(SETTLE, |d| painted(d, "change-menu:discard"));
    shell.click("change-menu:discard");
    shell.wait(SETTLE, |d| painted(d, "discard-confirm"));
    shell.click("discard-confirm");
    let (discarded, d) = shell.wait(SETTLE, |d| {
        listed(d, "unstaged").is_empty() && !painted(d, "discard-confirm")
    });
    j.guard(
        "Discard restores the committed content on disk and empties the list",
        discarded && read(&edit) == "fn edit() {}\n",
        json!({ "restored": read(&edit) == "fn edit() {}\n", "unstaged": listed(&d, "unstaged") }),
    );

    j.step("a row opens its diff tab, which paints the server's sides in both modes");
    distinct_mtime();
    std::fs::write(&edit, "fn edit() { changed() }\nfn added() {}\n").expect("edit the file");
    shell.wait(SETTLE, |d| painted(d, "change:u:src/edit.rs"));
    shell.click("change:u:src/edit.rs");
    let sides = io
        .handle()
        .block_on(j.call(
            &client,
            Request::WorktreeFileSides {
                id: ws.clone(),
                path: "src/edit.rs".into(),
                staged: false,
            },
        ))
        .expect("worktree_file_sides");
    let unified = expected(&sides, false);
    let (opened, d) = shell.wait(SETTLE, |d| {
        painted_rows(&view_of(d, "diff")).len() == unified.len()
    });
    let tab = view_of(&d, "diff");
    j.guard(
        "the tab is titled by the file, badged working, and paints every row a fresh diff gives",
        opened
            && active(&d).1 == "edit.rs"
            && tab["badge"] == json!("working")
            && tab["view"]["mode"] == json!("unified")
            && painted_rows(&tab) == unified,
        json!({ "title": active(&d).1, "rows": tab["view"]["rows"], "painted": painted_rows(&tab).len() }),
    );
    shell.click("diff-mode:split");
    let split = expected(&sides, true);
    let (switched, d) = shell.wait(SETTLE, |d| {
        let tab = view_of(d, "diff");
        tab["view"]["mode"] == json!("split") && painted_rows(&tab).len() == split.len()
    });
    j.guard(
        "Side by side paints the paired rows",
        switched && painted_rows(&view_of(&d, "diff")) == split,
        json!({ "rows": view_of(&d, "diff")["view"]["rows"] }),
    );

    j.step("a side past 2 MiB or with a NUL opens a diff tab that says so and builds no diff");
    let big = worktree.join("src").join("big.txt");
    let blob = worktree.join("src").join("blob.bin");
    std::fs::write(&big, "x".repeat(2 * 1024 * 1024 + 1)).expect("write a large file");
    std::fs::write(&blob, b"GPUI\0BLOB\n").expect("write a binary file");
    let mut refused = |path: &str, shown: &str| {
        let row = format!("change:u:{path}");
        shell.wait(SETTLE, |d| painted(d, &row));
        shell.click(&row);
        let key = format!("working:{path}");
        let (opened, d) = shell.wait(SETTLE, |d| {
            let tab = view_of(d, "diff");
            tab["key"] == json!(key) && tab["shown"] == json!(shown)
        });
        opened && view_of(&d, "diff")["view"].is_null()
    };
    let large = refused("src/big.txt", "tooLarge");
    let binary = refused("src/blob.bin", "binary");
    j.guard(
        "\"File too large to diff\" past 2 MiB and \"Binary file\" for a NUL in the first 8000 bytes, with no diff view",
        large && binary,
        json!({ "large": large, "binary": binary }),
    );
    std::fs::remove_file(&big).expect("remove the large file");
    std::fs::remove_file(&blob).expect("remove the binary file");
    shell.wait(SETTLE, |d| {
        listed(d, "unstaged") == ["modified:src/edit.rs"]
    });

    j.step("a file tab saves with the chord, and an outside write meets a conflict");
    shell.click("changes-pane:files");
    shell.wait(SETTLE, |d| painted(d, "files-dir:src"));
    shell.click("files-dir:src");
    shell.wait(SETTLE, |d| painted(d, "files-file:src/keep.rs"));
    shell.click("files-file:src/keep.rs");
    let (loaded, d) = shell.wait(SETTLE, |d| view_of(d, "file")["loaded"] == json!(true));
    j.guard(
        "the Files tree opens the file in a tab titled by its name",
        loaded
            && active(&d).1 == "keep.rs"
            && view_of(&d, "file")["text"] == json!("fn keep() {}\n"),
        json!({ "title": active(&d).1 }),
    );
    type_at_end(&mut shell, "GPUI_LINE");
    shell.key(save_chord());
    let (saved, _) = shell.wait(SETTLE, |d| {
        let v = view_of(d, "file");
        v["dirty"] == json!(false) && v["saving"] == json!(false)
    });
    j.guard(
        "the chord writes the buffer to disk",
        saved && read(&keep) == "fn keep() {}\nGPUI_LINE",
        json!({ "saved": read(&keep) == "fn keep() {}\nGPUI_LINE" }),
    );
    type_at_end(&mut shell, "GPUI_DIRTY");
    distinct_mtime();
    std::fs::write(&keep, "fn keep() { external() }\n").expect("write the file");
    shell.key(save_chord());
    let (refused, d) = shell.wait(SETTLE, |d| {
        view_of(d, "file")["error"]["code"] == json!("file_conflict")
    });
    j.guard(
        "the save meets file_conflict, keeps the buffer, and offers Reload",
        refused
            && view_of(&d, "file")["text"] == json!("fn keep() {}\nGPUI_LINEGPUI_DIRTY")
            && read(&keep) == "fn keep() { external() }\n"
            && painted(&d, "editor-reload"),
        json!({ "error": view_of(&d, "file")["error"]["code"] }),
    );
    shell.click("editor-reload");
    let (reloaded, _) = shell.wait(SETTLE, |d| {
        view_of(d, "file")["text"] == json!("fn keep() { external() }\n")
            && view_of(d, "file")["dirty"] == json!(false)
    });
    j.guard("Reload takes the disk's text", reloaded, json!({}));

    j.step("a commit expands to its files, and one opens its diff at that commit");
    sandbox.git(&worktree, &["add", "src"]);
    sandbox.git(&worktree, &["commit", "--quiet", "--message", "Keep it"]);
    let sha = sandbox.git(&worktree, &["rev-parse", "HEAD"]);
    j.alias(&sha, "$SHA");
    j.alias(sha[..7].to_string(), "$SHORT_SHA");
    shell.click("changes-pane:commits");
    let commit_row = format!("commit:{sha}");
    let (listed_commit, d) = shell.wait(SETTLE, |d| painted(d, &commit_row));
    j.guard(
        "the new commit tops the list",
        listed_commit && changes(&d)["commits"][0]["subject"] == json!("Keep it"),
        json!({ "subject": changes(&d)["commits"][0]["subject"] }),
    );
    shell.click(&commit_row);
    let file_row = format!("commit-file:{sha}:src/keep.rs");
    let (expanded, d) = shell.wait(SETTLE, |d| painted(d, &file_row));
    j.guard(
        "expanding it lists the files it changed",
        expanded
            && changes(&d)["commits"][0]["files"]
                == json!(["modified:src/edit.rs", "modified:src/keep.rs"]),
        json!({ "files": changes(&d)["commits"][0]["files"] }),
    );
    shell.click(&file_row);
    let sides = io
        .handle()
        .block_on(j.call(
            &client,
            Request::WorktreeCommitFileSides {
                id: ws.clone(),
                sha: sha.clone(),
                path: "src/keep.rs".into(),
            },
        ))
        .expect("worktree_commit_file_sides");
    let split = expected(&sides, true);
    let (shown, d) = shell.wait(SETTLE, |d| {
        painted_rows(&view_of(d, "diff")).len() == split.len()
    });
    let tab = view_of(&d, "diff");
    j.guard(
        "the commit's diff opens side by side, as last chosen, against its parent",
        shown
            && active(&d).1 == format!("keep.rs @ {}", &sha[..7])
            && tab["badge"] == json!(&sha[..7])
            && tab["view"]["mode"] == json!("split")
            && painted_rows(&tab) == split,
        json!({ "title": active(&d).1, "badge": tab["badge"], "rows": tab["view"]["rows"] }),
    );
    shell.click("diff-mode:unified");
    shell.wait(SETTLE, |d| {
        view_of(d, "diff")["view"]["mode"] == json!("unified")
    });

    j.step("view.toggleChangesSidebar hides and shows the sidebar");
    let (_, hid) = shell.chord("view.toggleChangesSidebar");
    let d = shell.dump();
    let hidden = hid && !painted(&d, "changes");
    let (_, showed) = shell.chord("view.toggleChangesSidebar");
    let d = shell.dump();
    j.guard(
        "the chord hides the sidebar, then brings it back",
        hidden && showed && painted(&d, "changes"),
        json!({}),
    );

    j.step("ws.ship opens the Ship check over the review's readiness, and Cancel closes it");
    let (gated, d) = shell.wait(SETTLE, |d| !d["shell"]["changes"]["ship"].is_null());
    let gate = d["shell"]["changes"]["ship"].clone();
    let (_, handled) = shell.chord("ws.ship");
    let (opened, _) = shell.wait(SETTLE, |d| {
        painted(d, "ship-check") && painted(d, "ship-check-ship")
    });
    let cancelled = shell.click("ship-check-cancel");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "ship-check"));
    j.guard(
        "with work and no PR, the chord opens the check, and Cancel ships nothing",
        gated && gate["ready"] == true && handled && opened && cancelled && closed,
        json!({ "ship": gate }),
    );

    ship_step(&mut j, &io, &mut shell, &client, &ws);
    offline_commit_step(&mut j, &mut shell, &worktree);

    let other = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Other work"));
    let other = text(&other, "/item/id");
    shell.wait(SETTLE, |d| painted(d, &format!("workstreams:{other}")));
    commit_step(
        &mut j, &io, &mut shell, &client, &sandbox, &ws, &other, &worktree,
    );
    folder_step(&mut j, &io, &mut shell, &client, &sandbox);

    shell.quit();
    drop(server);
    j.finish();
}

#[allow(clippy::too_many_arguments)] // the scenario's handles, as the other steps take them
fn commit_step(
    j: &mut Journey,
    io: &Io,
    shell: &mut Shell,
    client: &RpcClient,
    sandbox: &Sandbox,
    ws: &str,
    other: &str,
    worktree: &Path,
) {
    use hyprlayer_core::Stage;

    j.step("ws.commit starts one commit-stage session, through a press during the start and a sidebar rebuilt for another workstream");
    std::fs::write(worktree.join("README.md"), "# demo\n\nMore.\n").expect("edit the readme");
    shell.click("changes-pane:changes");
    shell.wait(SETTLE, |d| painted(d, "changes-commit"));
    // Held replies keep the start in flight while the press and the switches below land.
    shell.link().stalled.store(true, Relaxed);
    let (_, handled) = shell.chord("ws.commit");
    let at_press = changes(&shell.dump())["committing"].clone();
    let (_, early) = shell.chord("ws.commit");
    shell.click(&format!("workstreams:{other}"));
    let (away, _) = shell.wait(SETTLE, |d| changes(d)["workstream"] == json!(other));
    shell.click(&format!("workstreams:{ws}"));
    let (back, d) = shell.wait(SETTLE, |d| changes(d)["workstream"] == json!(ws));
    let rebuilt = changes(&d)["committing"].clone();
    shell.link().stalled.store(false, Relaxed);
    let (opened, d) = shell.wait(SETTLE, |d| {
        active(d).0 == "session" && active(d).1 == "Commit"
    });
    let key = commit_tabs(&d).first().cloned().unwrap_or_default();
    j.alias(&key, "$COMMIT_SESSION");
    let (released, _) = shell.wait(SETTLE, |d| changes(d)["committing"].is_null());
    let sessions = io
        .handle()
        .block_on(client.list_sessions(ws.to_string()))
        .expect("list_sessions");
    // On windows the launch fails with no harness, but the start still made its row.
    let commits: Vec<_> = sessions
        .iter()
        .filter(|s| s.stage == Stage::Commit)
        .collect();
    j.note("early_press", json!(early));
    j.guard(
        "the chord opens a Commit tab on a commit-stage session the server started",
        handled && opened && commits.iter().any(|s| s.id == key),
        json!({ "commit_sessions": commits.len() }),
    );
    j.guard(
        "the guard holds at a second press during the start and across the rebuilt sidebar, and the server made one commit-stage session",
        at_press == json!("starting")
            && away
            && back
            && rebuilt == json!("starting")
            && released
            && commits.len() == 1,
        json!({ "at_press": at_press, "rebuilt": rebuilt, "commit_sessions": commits.len() }),
    );
    #[cfg(unix)]
    let reached = reuse(j, io, shell, client, sandbox, ws, &key);
    #[cfg(not(unix))] // windows: no stub agent runs, so the session never takes a turn
    let reached = {
        let _ = sandbox;
        true
    };
    j.guard(
        "with a stub agent (unix), its first turn is the stage's commit prompt, and a later press sends it again in the same tab",
        reached,
        json!({}),
    );
}

/// Each Commit tab's session, in tab order.
fn commit_tabs(dump: &Value) -> Vec<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .filter(|t| t["title"] == json!("Commit"))
        .filter_map(|t| t["key"].as_str().map(str::to_string))
        .collect()
}

#[cfg(unix)]
fn reuse(
    j: &mut Journey,
    io: &Io,
    shell: &mut Shell,
    client: &RpcClient,
    sandbox: &Sandbox,
    ws: &str,
    key: &str,
) -> bool {
    use hyprlayer_core::pipeline::stage_prompt;
    use hyprlayer_core::{Harness, Stage};

    let commits = || {
        io.handle()
            .block_on(client.list_sessions(ws.to_string()))
            .expect("list_sessions")
            .iter()
            .filter(|s| s.stage == Stage::Commit)
            .count()
    };
    let view = io
        .handle()
        .block_on(client.list_all_workstreams())
        .expect("list_all_workstreams")
        .into_iter()
        .find(|w| w.item.id == ws)
        .expect("the workstream");
    let prompt = stage_prompt(
        Harness::Claude,
        Stage::Commit,
        "",
        &view.item.base_branch,
        &Default::default(),
        ws,
    );
    j.note("commit_prompt", json!(prompt));
    let escaped = serde_json::to_string(&prompt)
        .expect("encode the prompt")
        .trim_matches('"')
        .to_string();
    let log = sandbox.root.join("harness.log");
    let delivered = io.handle().block_on(hyprlayer_e2e::eventually(SETTLE, || {
        read(&log).contains(&escaped)
    }));
    let (live, _) = shell.wait(SETTLE, |d| {
        d["lists"]["sessions"]
            .as_array()
            .is_some_and(|s| s.iter().any(|r| r["key"] == json!(key)))
    });
    // The reuse sends the default body, which is the stage's own prompt.
    let before = read(&log).matches(&escaped).count();
    let (_, again) = shell.chord("ws.commit");
    let resent = io.handle().block_on(hyprlayer_e2e::eventually(SETTLE, || {
        read(&log).matches(&escaped).count() > before
    }));
    let (settled, _) = shell.wait(SETTLE, |d| changes(d)["committing"].is_null());
    let tabs = commit_tabs(&shell.dump());
    j.note("commit_tabs", json!(tabs.len()));
    delivered && live && again && resent && settled && tabs == [key] && commits() == 1
}

fn folder_step(j: &mut Journey, io: &Io, shell: &mut Shell, client: &RpcClient, sandbox: &Sandbox) {
    use hyprlayer_core::WorktreeMode;

    j.step("a folder workstream's sidebar shows only Files, and ws.commit does nothing");
    let folder = sandbox.home.join("notes");
    std::fs::create_dir_all(&folder).expect("create a plain folder");
    std::fs::write(folder.join("notes.md"), "# notes\n").expect("write a note");
    let path = folder.display().to_string();
    j.alias(&path, "$FOLDER");
    let ws = io.handle().block_on(async {
        client
            .import_local_folder(path.clone(), None)
            .await
            .expect("import_local_folder");
        client
            .create_workstream(
                path.clone(),
                "Notes".into(),
                None,
                WorktreeMode::Folder,
                None,
                None,
            )
            .await
            .expect("create_workstream")
            .item
            .id
    });
    j.alias(&ws, "$NOTES_WS");
    shell.wait(SETTLE, |d| painted(d, &format!("projects:{path}")));
    shell.click(&format!("projects:{path}"));
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (shown, d) = shell.wait(SETTLE, |d| {
        changes(d)["workstream"] == json!(ws) && painted(d, "files-file:notes.md")
    });
    j.guard(
        "the sidebar opens on Files, with no git header, Changes, Commits or Commit",
        shown
            && changes(&d)["pane"] == json!("files")
            && painted(&d, "changes-pane:files")
            && !painted(&d, "changes-pane:changes")
            && !painted(&d, "changes-pane:commits")
            && !painted(&d, "changes-commit")
            && !painted(&d, "changes-ahead-behind"),
        json!({ "folder": changes(&d)["folder"], "pane": changes(&d)["pane"] }),
    );
    std::fs::write(folder.join("notes.md"), "# notes\n\nMore.\n").expect("edit the note");
    let (_, handled) = shell.chord("ws.commit");
    let d = shell.dump();
    j.guard(
        "ws.commit opens no Commit tab",
        handled && commit_tabs(&d).is_empty() && active(&d).0 == "session",
        json!({ "tab": active(&d).0 }),
    );
}

/// Live Ship-stage sessions of `ws`, as the server lists them.
fn live_ships(io: &Io, client: &RpcClient, ws: &str) -> Vec<String> {
    io.handle()
        .block_on(client.list_active_sessions())
        .expect("list_active_sessions")
        .into_iter()
        .filter(|a| a.workstream.id == ws && a.session.stage == hyprlayer_core::Stage::Ship)
        .map(|a| a.session.id)
        .collect()
}

/// Ship from the check, twice: the second finds the first session rather than adding one.
fn ship_step(j: &mut Journey, io: &Io, shell: &mut Shell, client: &RpcClient, ws: &str) {
    j.step(
        "Ship from the check starts one Ship session; Ship again reaches that session, not another",
    );
    let press = |shell: &mut Shell| {
        shell.wait(SETTLE, |d| changes(d)["ship"]["shipping"] == json!(false));
        let (_, handled) = shell.chord("ws.ship");
        let (opened, _) = shell.wait(SETTLE, |d| painted(d, "ship-check-ship"));
        let pressed = shell.click("ship-check-ship");
        let (tabbed, _) = shell.wait(SETTLE, |d| {
            active(d).0 == "session" && active(d).1 == "Ship"
        });
        handled && opened && pressed && tabbed
    };
    let first = press(shell);
    let (one, _) = shell.wait(SETTLE, |_| live_ships(io, client, ws).len() == 1);
    let second = press(shell);
    shell.wait(SETTLE, |d| changes(d)["ship"]["shipping"] == json!(false));
    let after = live_ships(io, client, ws);
    j.guard(
        "each Ship opens the Ship tab, and one Ship session stays live",
        // windows: no harness, so the launch fails and no Ship session stays live.
        first && second && (!cfg!(unix) || (one && after.len() == 1)),
        json!({ "live_ship_sessions": after.len() }),
    );
}

/// `ws.commit` on a dirty worktree while the link is down.
fn offline_commit_step(j: &mut Journey, shell: &mut Shell, worktree: &Path) {
    j.step("ws.commit while the link is down says so, and the client keeps running");
    std::fs::write(worktree.join("README.md"), "# demo\n\nOffline.\n").expect("edit the readme");
    shell.click("changes-pane:changes");
    let (dirty, _) = shell.wait(SETTLE, |d| painted(d, "changes-commit"));
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("lost"));
    let (_, handled) = shell.chord("ws.commit");
    let (told, _) = shell.wait(SETTLE, |d| {
        d["shell"]["toast"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("Not connected"))
    });
    shell.link().cut(false);
    let (back, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    j.guard(
        "the press shows the not-connected toast, and the client reconnects after",
        dirty && lost && handled && told && back,
        json!({}),
    );
}
