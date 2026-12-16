//! The GPUI shell's project surfaces against the real server: the never-connected screen, the
//! board's triage and table views, the Lead's queue and a failed ask, a plain folder imported
//! and worked in place, and owner avatars. A sent ask is `gpui_lead_ask`. Needs `--features gpui`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gpui::Focusable as _;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, page, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

const SETTLE: Duration = Duration::from_secs(30);

/// The owner whose avatar the stub serves; the sandbox has no internet, so
/// `HYPRLAYER_AVATAR_BASE_URL` points the server's fetch at a loopback stub.
const AVATAR_OWNER: &str = "acme-e2e";

/// An 8x8 RGB PNG, so the bytes the desktop decodes are a real image.
const AVATAR_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x08, 0x08, 0x02, 0x00, 0x00, 0x00, 0x4b, 0x6d, 0x29,
    0xdc, 0x00, 0x00, 0x00, 0x11, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x38, 0x63, 0xec, 0x82,
    0x15, 0x31, 0x0c, 0x2d, 0x09, 0x00, 0xaf, 0x99, 0x50, 0xc1, 0x1e, 0xf5, 0x66, 0x85, 0x00, 0x00,
    0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// github.com's avatar route on loopback: `GET /<owner>.png` and nothing else.
/// Returns its base URL and the count of requests it answered.
async fn avatar_stub() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the avatar stub");
    let base = format!("http://{}", listener.local_addr().expect("stub address"));
    let served = Arc::new(AtomicUsize::new(0));
    let count = served.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let count = count.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let read = stream.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..read]);
                let wanted = format!("GET /{AVATAR_OWNER}.png");
                let response = if head.starts_with(&wanted) {
                    count.fetch_add(1, Ordering::SeqCst);
                    let mut out = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        AVATAR_PNG.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(AVATAR_PNG);
                    out
                } else {
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                };
                let _ = stream.write_all(&response).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (base, served)
}

/// Every painted id naming an avatar, so a failed guard says what was drawn.
fn avatar_ids(dump: &Value) -> Vec<String> {
    dump["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .filter(|id| id.contains("avatar"))
        .map(str::to_string)
        .collect()
}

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
        if let Some(a) = n.lead_ask(cx) {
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
    let mut sandbox = Sandbox::new();
    let (avatar_base, served) = io.handle().block_on(avatar_stub());
    sandbox.set_env("HYPRLAYER_AVATAR_BASE_URL", avatar_base);
    let mut j = Journey::new("gpui_project_surfaces", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    // The owner the sidebar avatar is read for; a folder project has no origin.
    // Bare `owner/name`, not a github.com URL: `origin_url` reads it verbatim and
    // the parser takes the owner from it, but git cannot reach off the machine.
    sandbox.git(
        &repo,
        &["remote", "add", "origin", &format!("{AVATAR_OWNER}/demo")],
    );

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
        d["connection"]["state"] == json!("connected") && painted(d, "rail-home")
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
    // The table's rows are per agent by default, and these workstreams run none, so it lists them
    // by workstream.
    let rows = |view: &str| match view {
        "table" => "table-row",
        _ => "card",
    };
    let shows = |d: &Value, view: &str| {
        d["shell"]["board"]["view"] == json!(view)
            && [&first, &second]
                .iter()
                .all(|id| painted(d, &format!("{}:{id}", rows(view))))
    };
    let (board, _) = shell.wait(SETTLE, |d| page(d) == "board" && shows(d, "board"));
    j.guard("the board view lists both cards", board, json!({}));
    for view in ["triage", "table", "board"] {
        shell.click(&format!("board-view-{view}"));
        if view == "table" {
            shell.wait(SETTLE, |d| painted(d, "table-rows-workstreams"));
            shell.click("table-rows-workstreams");
        }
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
        lead(d)["sending"] == json!(false) && lead(d)["error"].is_object()
    });
    let error = &lead(&d)["error"];
    j.guard(
        "with the Lead off, the send fails in the ask bar with its remedy, and the draft stays",
        disabled
            && failed
            && lead(&d)["ask"] == json!("E2E_KEEP")
            && error["code"] == json!("lead_disabled")
            && error["remedy"].is_string()
            && d["shell"]["toast"]["bad"] != json!(true),
        json!({
            "ask": lead(&d)["ask"],
            "error": error,
            "toast": d["shell"]["toast"]["message"],
        }),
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

    j.step("the sidebar draws the owner's avatar, and a letter tile with no origin");
    let picture = format!("project-avatar:{project}");
    let tile = format!("project-avatar-letter:{folder_path}");
    let no_tile = format!("project-avatar-letter:{project}");
    let (drawn, d) = shell.wait(SETTLE, |d| {
        painted(d, &picture) && painted(d, &tile) && !painted(d, &no_tile)
    });
    let fetched = served.load(Ordering::SeqCst);
    j.guard(
        "the GitHub project shows its picture, the folder project its letter, on one fetch",
        drawn && fetched == 1,
        json!({ "fetched": fetched, "avatars": avatar_ids(&d) }),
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
