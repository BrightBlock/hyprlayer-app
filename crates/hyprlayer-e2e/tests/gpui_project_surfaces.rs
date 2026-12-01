//! The GPUI shell's project surfaces against the real server: the never-connected screen, the
//! board's triage and table views, the Lead's queue and a failed ask, and a plain folder imported
//! and worked in place. A sent ask is `gpui_lead_ask`. Needs `--features gpui`.

use std::time::Duration;

use gpui::Focusable as _;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);

fn lead(dump: &Value) -> &Value {
    &dump["shell"]["lead"]
}

fn queue(dump: &Value) -> Vec<String> {
    lead(dump)["queue"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// Focuses the dock's ask field, types `text` and presses Enter.
fn ask(shell: &mut Shell, text: &str) {
    shell.nav(|n, window, cx| {
        if let Some((_, a)) = &n.lead_ask {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text(text);
    shell.key("enter");
}

fn lead_off(io: &Io, j: &mut Journey, client: &hyprlayer_server::client::RpcClient) -> bool {
    io.handle().block_on(async {
        let current = j
            .call(client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        let mut settings: AppSettings =
            serde_json::from_value(current).expect("decode the current settings");
        let mut lead = settings.agent_control.lead();
        lead.enabled = false;
        settings.agent_control.lead = Some(lead);
        j.call(client, Request::SetAppSettings { settings })
            .await
            .is_ok()
    })
}

#[test]
fn gpui_project_surfaces() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_project_surfaces", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);

    j.step("a launch that never connects blocks behind the server dialog until the server is up");
    let mut shell = Shell::open(&io, &sandbox);
    let (blocked, dump) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("blocked") && painted(d, "hosts-dialog")
    });
    j.guard(
        "the dialog names the problem and offers Relaunch, with no way to dismiss it",
        blocked
            && painted(&dump, "hosts-message")
            && painted(&dump, "hosts-relaunch")
            && !painted(&dump, "hosts-dialog-close"),
        json!({ "state": dump["connection"]["state"], "title": dump["connection"]["title"] }),
    );
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let (up, dump) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, "projects")
    });
    j.guard(
        "the paced retry connects and the dialog clears",
        up && !painted(&dump, "hosts-dialog"),
        json!({ "state": dump["connection"]["state"] }),
    );

    j.step("the board's triage and table views list the project's workstreams");
    let (first, second) = io.handle().block_on(async {
        let a = create_workstream(&mut j, &client, &project, "Triage one").await;
        let b = create_workstream(&mut j, &client, &project, "Triage two").await;
        (text(&a, "/item/id"), text(&b, "/item/id"))
    });
    shell.click(&format!("projects:{project}"));
    let cards = [format!("card:{first}"), format!("card:{second}")];
    let shows = |d: &Value, view: &str| {
        d["shell"]["board"]["view"] == json!(view) && cards.iter().all(|c| painted(d, c))
    };
    let (board, _) = shell.wait(SETTLE, |d| page(d) == "board" && shows(d, "board"));
    j.guard("the board view lists both cards", board, json!({}));
    for view in ["triage", "table", "board"] {
        shell.click(&format!("board-view-{view}"));
        let (ok, d) = shell.wait(SETTLE, |d| shows(d, view));
        j.guard(
            &format!("the {view} view is selected and lists both"),
            ok,
            json!({ "view": d["shell"]["board"]["view"] }),
        );
    }

    j.step("the Lead's queue follows the server, reorders, and its panel toggles");
    let (a, b) = io.handle().block_on(async {
        let mut add = async |title: &str| {
            let item = j
                .call(
                    &client,
                    Request::AddLeadQueueItem {
                        project_path: project.clone(),
                        title: title.into(),
                        summary: format!("{title}, from the E2E"),
                    },
                )
                .await
                .expect("add_lead_queue_item");
            text(&item, "/id")
        };
        let a = add("First up").await;
        let b = add("Then this").await;
        (a, b)
    });
    j.alias(&a, "$ITEM_A");
    j.alias(&b, "$ITEM_B");
    let (queued, d) = shell.wait(SETTLE, |d| queue(d) == [a.clone(), b.clone()]);
    j.guard(
        "both queued items show, in order",
        queued,
        json!({ "queue": lead(&d)["queue"] }),
    );
    let project_path = project.clone();
    let order = vec![b.clone(), a.clone()];
    shell.nav(move |n, window, cx| n.reorder_lead_queue(&project_path, order, window, cx));
    let (reordered, d) = shell.wait(SETTLE, |d| queue(d) == [b.clone(), a.clone()]);
    j.guard(
        "a reorder lands on the server and comes back",
        reordered,
        json!({ "queue": lead(&d)["queue"] }),
    );
    let (_, hid) = shell.chord("view.toggleLeadPanel");
    let hidden = lead(&shell.dump())["panel"] == json!(false);
    let (_, showed) = shell.chord("view.toggleLeadPanel");
    let shown = lead(&shell.dump())["panel"] == json!(true);
    j.guard(
        "view.toggleLeadPanel hides and shows the panel",
        hid && hidden && showed && shown,
        json!({}),
    );

    j.step("a failed ask keeps its text");
    let disabled = lead_off(&io, &mut j, &client);
    ask(&mut shell, "E2E_KEEP");
    let (failed, d) = shell.wait(SETTLE, |d| {
        lead(d)["sending"] == json!(false) && d["shell"]["toast"]["bad"] == json!(true)
    });
    j.guard(
        "with the Lead off, the send fails and the draft stays",
        disabled && failed && lead(&d)["ask"] == json!("E2E_KEEP"),
        json!({ "ask": lead(&d)["ask"], "toast": d["shell"]["toast"]["message"] }),
    );
    j.step("project.open on a plain folder imports it without git, and create works in place");
    let folder = sandbox.home.join("notes");
    std::fs::create_dir_all(&folder).expect("create a plain folder");
    std::fs::write(folder.join("notes.md"), "# notes\n").expect("write a note");
    let folder_path = folder.display().to_string();
    j.alias(&folder_path, "$FOLDER");
    let picked = folder_path.clone();
    shell.nav(move |n, window, cx| n.import_project(picked, window, cx));
    let (opened, d) = shell.wait(SETTLE, |d| {
        page(d) == "board" && d["shell"]["route"]["project"] == json!(folder_path)
    });
    let source = io
        .handle()
        .block_on(client.get_project(folder_path.clone()))
        .ok()
        .flatten()
        .map(|p| p.project.source);
    j.guard(
        "it opens as a folder project, with no repository made",
        opened
            && source == Some(hyprlayer_core::ProjectSource::Folder)
            && !folder.join(".git").exists(),
        json!({ "route": d["shell"]["route"], "source": source.map(|s| s.as_str()) }),
    );
    shell.click(&format!("projects:{folder_path}"));
    shell.chord("ws.new");
    let (dialog, _) = shell.wait(SETTLE, |d| painted(d, "create-submit"));
    shell.type_text("Notes pass");
    shell.click("create-submit");
    let (created, d) = shell.wait(SETTLE, |d| page(d) == "workstream");
    let made = d["shell"]["route"]["workstream"]
        .as_str()
        .map(str::to_string);
    if let Some(id) = &made {
        j.alias(id, "$NOTES_WS");
    }
    let mode = io
        .handle()
        .block_on(client.list_all_workstreams())
        .ok()
        .and_then(|l| l.into_iter().find(|w| Some(&w.item.id) == made.as_ref()))
        .map(|w| (w.item.worktree_mode, w.item.worktree_path));
    j.guard(
        "the new workstream runs in the folder itself, still with no repository",
        dialog
            && created
            && mode
                == Some((
                    hyprlayer_core::WorktreeMode::Folder,
                    folder.display().to_string(),
                ))
            && !folder.join(".git").exists(),
        json!({
            "dialog": dialog,
            "route": d["shell"]["route"],
            "mode": mode.as_ref().map(|(m, _)| m.as_str()),
        }),
    );

    j.step("the kept draft, sent with the server gone, stays");
    let mut server = server;
    let killed = io.handle().block_on(server.kill());
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("lost"));
    shell.click(&format!("projects:{project}"));
    ask(&mut shell, "");
    let (kept, d) = shell.wait(SETTLE, |d| {
        lead(d)["sending"] == json!(false) && lead(d)["ask"] == json!("E2E_KEEP")
    });
    j.guard(
        "the send fails at once and the draft stays",
        killed && lost && kept,
        json!({ "ask": lead(&d)["ask"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
