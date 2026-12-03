//! The GPUI project menu (`Root.tsx`'s project `ContextMenu`), `RemoveProjectDialog`, the empty
//! board (`NoWorktreeBlank`) and the board title's Switch project picker, against the real server,
//! driven by right-clicks, clicks and keys. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard};
use hyprlayer_e2e::{json, text, Journey, Sandbox, Server, Value};
use hyprlayer_server::rpc::Request;
use hyprlayer_ui::type_scale::Type;

const SETTLE: Duration = Duration::from_secs(30);
const KEYS: Duration = Duration::from_secs(3);
const MENU: [&str; 4] = [
    "menu:open",
    "menu:new-workstream",
    "menu:project-settings",
    "menu:remove-project",
];

fn remove(d: &Value) -> &Value {
    &d["shell"]["removeProject"]
}

fn blank(d: &Value) -> &Value {
    &d["shell"]["board"]["blank"]
}

fn listed(d: &Value, path: &str) -> bool {
    d["lists"]["projects"]
        .as_array()
        .is_some_and(|l| l.iter().any(|r| r["key"].as_str() == Some(path)))
}

fn on_board(d: &Value, path: &str) -> bool {
    page(d) == "board" && d["shell"]["route"]["project"] == json!(path)
}

/// The menu's items top to bottom, as painted.
fn menu_order(shell: &mut Shell) -> Vec<&'static str> {
    let mut items: Vec<(f32, &'static str)> = MENU
        .iter()
        .filter_map(|id| shell.bounds_of(id).map(|b| (f32::from(b.origin.y), *id)))
        .collect();
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    items.into_iter().map(|(_, id)| id).collect()
}

/// Right-clicks a project's sidebar row and picks Remove project….
fn open_remove(shell: &mut Shell, path: &str) -> bool {
    shell.right_click(&format!("projects:{path}"));
    shell.wait(SETTLE, |d| painted(d, "menu:remove-project"));
    shell.click("menu:remove-project");
    shell
        .wait(SETTLE, |d| {
            remove(d)["path"] == json!(path) && painted(d, "remove-project-confirm")
        })
        .0
}

/// Escape closes a dialog a guard left open.
fn close_remove(shell: &mut Shell) {
    if !remove(&shell.dump()).is_null() {
        shell.key("escape");
        shell.dismissed(|d| remove(d).is_null());
    }
}

fn import(
    j: &mut Journey,
    io: &Io,
    client: &hyprlayer_server::client::RpcClient,
    request: Request,
) -> String {
    let project = io
        .handle()
        .block_on(j.call(client, request))
        .expect("import a project");
    text(&project, "/path")
}

#[test]
fn gpui_project_remove() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_project_remove", &sandbox);
    let given = |p: &Path| sandbox.as_given(p).display().to_string();
    let alpha = sandbox.fixture_repo("alpha", &[("README.md", "# alpha\n")]);
    let beta = sandbox.fixture_repo("beta", &[("README.md", "# beta\n")]);
    let gamma = sandbox.fixture_repo("gamma", &[("README.md", "# gamma\n")]);
    let long_name = "a-project-whose-name-runs-on-".repeat(7);
    let long = sandbox.fixture_repo(&long_name, &[("README.md", "# long\n")]);
    let notes = sandbox.home.join("notes");
    std::fs::create_dir_all(&notes).expect("create a plain folder");
    std::fs::write(notes.join("notes.md"), "# notes\n").expect("write a note");

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle().block_on(onboard(&mut j, &client));
    let git_import = |path: String| Request::ImportProject {
        path,
        branch: None,
        directory_name: None,
        thoughts_dir: None,
        profile: None,
        bootstrap_user: None,
    };
    let a = import(&mut j, &io, &client, git_import(given(&alpha)));
    let b = import(&mut j, &io, &client, git_import(given(&beta)));
    let c = import(
        &mut j,
        &io,
        &client,
        Request::ImportLocalFolder {
            path: given(&notes),
            directory_name: None,
        },
    );
    let g = import(&mut j, &io, &client, git_import(given(&gamma)));
    let l = import(&mut j, &io, &client, git_import(given(&long)));
    for (path, alias) in [
        (&a, "$ALPHA"),
        (&b, "$BETA"),
        (&c, "$NOTES"),
        (&g, "$GAMMA"),
        (&l, "$LONG"),
    ] {
        j.alias(path, alias);
    }
    io.handle()
        .block_on(create_workstream(&mut j, &client, &a, "Ship it"));
    // A project with no workstreams shows the blank board, which has no title.
    io.handle()
        .block_on(create_workstream(&mut j, &client, &l, "Long"));
    let parked = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &b, "Parked"));
    j.alias(text(&parked, "/item/id"), "$PARKED");
    io.handle()
        .block_on(j.call(
            &client,
            Request::ArchiveWorkstream {
                id: text(&parked, "/item/id"),
                skip_scripts: false,
            },
        ))
        .expect("archive_workstream");
    // Gone before the first read, so the list reports it missing from disk.
    std::fs::remove_dir_all(&gamma).expect("delete gamma's directory");

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 1100.0);
    let rows = [&a, &b, &c, &g].map(|p| format!("projects:{p}"));
    shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && rows.iter().all(|r| painted(d, r))
    });

    j.step("a project's context menu offers Open, New workstream…, Project settings… and Remove project…, in order");
    let opened = shell.right_click(&rows[0]);
    let (shown, _) = shell.wait(SETTLE, |d| MENU.iter().all(|id| painted(d, id)));
    let git_menu = menu_order(&mut shell);
    j.guard(
        "right-clicking a repository's row paints the menu's items top to bottom",
        opened && shown && git_menu == MENU,
        json!({ "items": git_menu }),
    );
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "menu:remove-project"));
    j.guard(
        "Escape closes the menu",
        shown && closed,
        json!({ "closed": closed }),
    );
    shell.right_click(&rows[2]);
    shell.wait(SETTLE, |d| MENU.iter().all(|id| painted(d, id)));
    let folder_menu = menu_order(&mut shell);
    j.guard(
        "a folder project's menu is the same menu: Tauri hides nothing for folders",
        folder_menu == MENU && folder_menu == git_menu,
        json!({ "items": folder_menu }),
    );
    shell.click("menu:open");
    let (open, _) = shell.wait(SETTLE, |d| on_board(d, &c));
    j.guard(
        "Open shows that project's board",
        open,
        json!({ "route": shell.dump()["shell"]["route"] }),
    );

    j.step("Project settings… opens that project's settings");
    shell.right_click(&rows[0]);
    shell.wait(SETTLE, |d| painted(d, "menu:project-settings"));
    shell.click("menu:project-settings");
    let (settings, d) = shell.wait(SETTLE, |d| {
        d["shell"]["projectSettings"]["title"] == json!("Project settings: alpha")
            && painted(d, "psettings-title")
    });
    j.guard(
        "the menu item opens the Project settings dialog on the project right-clicked",
        settings && d["shell"]["projectSettings"]["path"] == json!(a),
        json!({ "settings": d["shell"]["projectSettings"]["path"], "title": d["shell"]["projectSettings"]["title"] }),
    );
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["projectSettings"].is_null());

    j.step("an empty repository's board is the blank state, with its restore offer");
    shell.click(&rows[1]);
    // The restore offer comes from the archived worktrees' own query, which can land after the board.
    let (shown, d) = shell.wait(SETTLE, |d| {
        on_board(d, &b) && painted(d, "board-blank-new") && painted(d, "board-blank-restore")
    });
    j.guard(
        "no active workstream: the blank state replaces the board, header and all",
        shown
            && blank(&d)["title"] == json!("Start the first branch.")
            && blank(&d)["action"] == json!("New worktree")
            && !painted(&d, "board-new")
            && !painted(&d, "project-picker"),
        json!({ "blank": blank(&d), "header": painted(&d, "board-new") }),
    );
    j.guard(
        "one archived worktree: Restore an archived one, and the hint counts it",
        painted(&d, "board-blank-restore")
            && blank(&d)["archived"] == json!("1 archived worktree can be restored"),
        json!({ "restore": painted(&d, "board-blank-restore"), "archived": blank(&d)["archived"] }),
    );
    // `BlankArt`: the art spans the blank's width at 1440:940, anchored to its bottom.
    let art = shell.bounds_of("board-blank-art").map(|b| {
        let area = shell.bounds_of("board-blank");
        let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
        let bottom = f32::from(b.origin.y) + h;
        area.map(|a| {
            (
                (w - f32::from(a.size.width)).abs() <= 1.0,
                (h - w * 940.0 / 1440.0).abs() <= 1.0,
                (bottom - f32::from(a.origin.y) - f32::from(a.size.height)).abs() <= 1.0,
            )
        })
    });
    j.guard(
        "the session art fills the blank's width at its 1440:940 ratio, sitting on its bottom",
        art.flatten() == Some((true, true, true)),
        json!({ "art": art.flatten().map(|(w, r, b)| json!({ "fullWidth": w, "ratio": r, "bottom": b })) }),
    );
    shell.click("board-blank-restore");
    let (restore, _) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"]["kind"] == json!("archive")
    });
    j.guard(
        "Restore an archived one opens the archived worktrees",
        restore,
        json!({ "overlay": shell.dump()["shell"]["overlay"]["kind"] }),
    );
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["overlay"].is_null());
    shell.click("board-blank-new");
    let (create, _) = shell.wait(SETTLE, |d| painted(d, "create-submit"));
    j.guard(
        "New worktree opens the create dialog",
        create,
        json!({ "dialog": create }),
    );
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "create-submit"));

    j.step("an empty folder project's blank state starts a session");
    shell.click(&rows[2]);
    let (shown, d) = shell.wait(SETTLE, |d| on_board(d, &c) && painted(d, "board-blank-new"));
    j.guard(
        "the folder copy and New session; nothing archived, so no restore offer",
        shown
            && blank(&d)["title"] == json!("Start the first session.")
            && blank(&d)["action"] == json!("New session")
            && blank(&d)["archived"].is_null()
            && !painted(&d, "board-blank-restore"),
        json!({ "blank": blank(&d) }),
    );

    j.step("the board title's picker switches projects");
    shell.click(&rows[0]);
    shell.wait(SETTLE, |d| on_board(d, &a) && painted(d, "project-picker"));
    shell.click("project-picker");
    let picks = [&a, &b, &c, &g].map(|p| format!("project-picker:{p}"));
    let (listed_all, d) = shell.wait(SETTLE, |d| picks.iter().all(|p| painted(d, p)));
    j.guard(
        "it lists every project and checks the current one",
        listed_all && d["shell"]["board"]["picker"]["checked"] == json!(a),
        json!({ "picker": d["shell"]["board"]["picker"] }),
    );
    shell.key("escape");
    let (dismissed, _) = shell.wait(SETTLE, |d| !painted(d, &picks[1]));
    shell.click("project-picker");
    shell.wait(SETTLE, |d| painted(d, &picks[1]));
    shell.click(&picks[1]);
    let (switched, d) = shell.wait(SETTLE, |d| on_board(d, &b));
    j.guard(
        "Escape closes it, and picking another project opens that project's board",
        dismissed && switched && !painted(&d, &picks[1]),
        json!({ "route": d["shell"]["route"] }),
    );

    j.step("a long project name stops at 40 characters, and its picker stays inside the window");
    let long_row = format!("projects:{l}");
    shell.click(&long_row);
    shell.wait(SETTLE, |d| on_board(d, &l) && painted(d, "board-title"));
    let ch = f32::from(shell.nav(|_, window, cx| Type::H2.ch(window, cx)));
    let title = shell
        .bounds_of("board-title")
        .map(|b| f32::from(b.size.width));
    j.guard(
        "the title is 40ch wide, Tauri's `max-w-[40ch]`",
        title.is_some_and(|w| (w - 40.0 * ch).abs() <= 1.0),
        json!({ "capped": title.is_some_and(|w| w <= 40.0 * ch + 1.0) }),
    );
    shell.resize(1180.0, 620.0);
    shell.click("project-picker");
    let long_pick = format!("project-picker:{l}");
    shell.wait(SETTLE, |d| painted(d, &long_pick));
    let menu = shell.bounds_of("project-picker-menu");
    let inside = menu.is_some_and(|m| {
        f32::from(m.origin.x) >= 8.0 && f32::from(m.origin.x + m.size.width) <= 1180.0 - 8.0 + 0.5
    });
    shell.key("escape");
    shell.dismissed(|d| !painted(d, &long_pick));
    shell.resize(1440.0, 1100.0);
    j.guard(
        "at 1180 wide the menu keeps 8px from both window edges",
        inside,
        json!({ "inside": inside }),
    );
    shell.click(&rows[1]);
    shell.wait(SETTLE, |d| on_board(d, &b));

    j.step("Cancel leaves the project");
    let opened = open_remove(&mut shell, &b);
    let d = shell.dump();
    j.guard(
        "the dialog names the project, offers to delete its directory, unchecked, and confirms with Remove",
        opened
            && remove(&d)["name"] == json!("beta")
            && remove(&d)["canDeleteFiles"] == json!(true)
            && remove(&d)["deleteFiles"] == json!(false)
            && remove(&d)["confirm"] == json!("Remove")
            && remove(&d)["warning"] == json!("Your own directory. Can't be undone.")
            && painted(&d, "remove-project-delete-files"),
        json!({ "dialog": remove(&d) }),
    );
    shell.click("remove-project-cancel");
    let (closed, d) = shell.wait(SETTLE, |d| remove(d).is_null());
    j.guard(
        "Cancel closes it and the project stays listed",
        closed && listed(&d, &b) && on_board(&d, &b),
        json!({ "listed": listed(&d, &b) }),
    );

    j.step("Tab walks the box, Cancel and Remove, and Space presses whichever has focus, as Tauri's native controls do");
    open_remove(&mut shell, &b);
    let box_first = shell.key("space")
        && shell
            .wait(KEYS, |d| remove(d)["deleteFiles"] == json!(true))
            .0;
    let cancel_pressed =
        shell.key("tab") && shell.key("space") && shell.wait(KEYS, |d| remove(d).is_null()).0;
    close_remove(&mut shell);
    open_remove(&mut shell, &b);
    let wrapped = ["tab", "tab", "tab", "shift-tab", "shift-tab", "space"]
        .iter()
        .all(|k| shell.key(k))
        && shell.wait(KEYS, |d| remove(d).is_null()).0;
    close_remove(&mut shell);
    open_remove(&mut shell, &a);
    let pressed = ["tab", "tab", "space"].iter().all(|k| shell.key(k));
    let (confirm_pressed, d) = shell.wait(SETTLE, |d| pressed && remove(d)["error"].is_string());
    let box_kept = remove(&d)["deleteFiles"] == json!(false);
    close_remove(&mut shell);
    let d = shell.dump();
    j.guard(
        "the box holds focus first; Tab, Space presses Cancel; Tab wraps and Shift-Tab steps back; Space on Remove confirms without ticking the box",
        box_first && cancel_pressed && wrapped && confirm_pressed && box_kept && listed(&d, &b),
        json!({
            "boxFirst": box_first,
            "cancelPressed": cancel_pressed,
            "wrapped": wrapped,
            "confirmPressed": confirm_pressed,
            "boxKept": box_kept,
        }),
    );

    j.step("removing a project with an active workstream fails in place");
    open_remove(&mut shell, &a);
    shell.click("remove-project-confirm");
    let (failed, d) = shell.wait(SETTLE, |d| {
        remove(d)["error"].is_string() && remove(d)["pending"] == json!(false)
    });
    j.guard(
        "the server refuses: the dialog stays open on its error and the project stays",
        failed
            && painted(&d, "remove-project-error")
            && remove(&d)["remedy"] == json!("Archive its workstreams first, then remove the project.")
            && listed(&d, &a),
        json!({ "error": remove(&d)["error"], "remedy": remove(&d)["remedy"], "listed": listed(&d, &a) }),
    );
    shell.click("remove-project-error:dismiss");
    let (dismissed, d) = shell.wait(SETTLE, |d| remove(d)["error"].is_null());
    shell.click("remove-project-cancel");
    let (closed, _) = shell.wait(SETTLE, |d| remove(d).is_null());
    j.guard(
        "the error dismisses, then Cancel closes the dialog",
        failed && dismissed && closed && !painted(&d, "remove-project-error"),
        json!({ "dismissed": dismissed, "closed": closed }),
    );

    j.step("Remove keeps the files and leaves the removed project's page");
    open_remove(&mut shell, &b);
    shell.click("remove-project-confirm");
    let (gone, d) = shell.wait(SETTLE, |d| remove(d).is_null() && !listed(d, &b));
    j.guard(
        "beta leaves the sidebar, the page goes home, and its directory stays",
        gone && page(&d) == "home" && !painted(&d, &rows[1]) && beta.join("README.md").is_file(),
        json!({ "route": d["shell"]["route"], "files_kept": beta.join("README.md").is_file() }),
    );

    j.step("Back to the removed project shows project_not_found, not a board");
    shell.chord("nav.back");
    let (shown, d) = shell.wait(SETTLE, |d| painted(d, "page-error"));
    j.guard(
        "the route returns to beta, the not-found note paints, and New session does not",
        shown && on_board(&d, &b) && !painted(&d, "board-blank-new"),
        json!({ "page": page(&d), "error": painted(&d, "page-error") }),
    );

    j.step("Remove & delete takes the directory too, and another project's page stays");
    shell.click(&rows[0]);
    shell.wait(SETTLE, |d| on_board(d, &a));
    open_remove(&mut shell, &c);
    shell.click("remove-project-delete-files");
    let (checked, d) = shell.wait(SETTLE, |d| remove(d)["deleteFiles"] == json!(true));
    j.guard(
        "checking the box makes the confirm Remove & delete",
        checked && remove(&d)["confirm"] == json!("Remove & delete"),
        json!({ "confirm": remove(&d)["confirm"] }),
    );
    shell.click("remove-project-confirm");
    let (gone, d) = shell.wait(SETTLE, |d| remove(d).is_null() && !listed(d, &c));
    j.guard(
        "the folder project and its directory are gone; alpha's board is still shown",
        gone && !notes.exists() && on_board(&d, &a),
        json!({ "route": d["shell"]["route"], "files_gone": !notes.exists() }),
    );

    j.step("a project gone from disk only has its entry to remove");
    let opened = open_remove(&mut shell, &g);
    let d = shell.dump();
    j.guard(
        "no delete option, the gone-from-disk note instead, and Remove",
        opened
            && remove(&d)["canDeleteFiles"] == json!(false)
            && remove(&d)["confirm"] == json!("Remove")
            && painted(&d, "remove-project-gone")
            && !painted(&d, "remove-project-delete-files"),
        json!({ "dialog": remove(&d) }),
    );
    shell.click("remove-project-confirm");
    let (gone, d) = shell.wait(SETTLE, |d| remove(d).is_null() && !listed(d, &g));
    j.guard(
        "the entry goes",
        gone && listed(&d, &a),
        json!({ "projects": d["lists"]["projects"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
