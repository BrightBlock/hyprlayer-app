//! The GPUI shell's project surfaces against the real server: the never-connected screen, the
//! board's triage and table views, the Lead's queue and a failed ask, a plain folder imported
//! and worked in place, and owner avatars. A sent ask is `gpui_lead_ask`. Needs `--features gpui`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use gpui::{Focusable as _, point, px};
use hyprlayer_core::models::{ProjectIcon, TileColor};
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

const WIDE_PNG: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/fixtures/images/wide-300x200.png"
);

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

fn badge(dump: &Value, path: &str, initials: &str) -> Option<String> {
    painted_like(dump, &format!("project-avatar-badge:{path}:{initials}:"))
        .first()
        .and_then(|id| id.rsplit(':').next())
        .map(str::to_string)
}

fn icon(dump: &Value) -> &Value {
    &dump["shell"]["projectSettings"]["icon"]
}

fn icon_kind(dump: &Value) -> &Value {
    &icon(dump)["current"]["kind"]
}

fn painted_like(dump: &Value, prefix: &str) -> Vec<String> {
    dump["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .filter(|id| id.starts_with(prefix))
        .map(str::to_string)
        .collect()
}

fn stored_icons(dir: &Path) -> Vec<(u32, u32)> {
    let edge = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .filter(|png| png.len() > 24 && png.starts_with(b"\x89PNG"))
        .map(|png| (edge(&png[16..20]), edge(&png[20..24])))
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
        &[
            "remote",
            "add",
            "origin",
            &format!("{AVATAR_OWNER}/hyprlayer-app"),
        ],
    );
    let tools = sandbox.fixture_repo("tools", &[("README.md", "# tools\n")]);
    sandbox.git(
        &tools,
        &[
            "remote",
            "add",
            "origin",
            &format!("{AVATAR_OWNER}/hyprlayer-cli"),
        ],
    );
    let cache = sandbox.fixture_repo("cache", &[("README.md", "# cache\n")]);
    sandbox.git(
        &cache,
        &[
            "remote",
            "add",
            "origin",
            &format!("{AVATAR_OWNER}/hyprlayer-cache"),
        ],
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

    j.step(
        "the pointer moved straight from one rail tile to the next shows each tile's tooltip, or the Library's sync card",
    );
    let tile = format!("projects:{project}");
    shell.move_to(point(px(600.0), px(300.0)));
    let card = ["rail-library-card", "rail-library-open"];
    let moves: [(&str, &str, &[&str]); 9] = [
        ("hover", "rail-home", &["tooltip:Home"]),
        ("hover", tile.as_str(), &["tooltip:demo"]),
        ("click", tile.as_str(), &["tooltip:Hide demo panel"]),
        ("hover", "rail-library", &card),
        ("hover", "rail-home", &["tooltip:Home"]),
        ("hover", tile.as_str(), &["tooltip:Hide demo panel"]),
        ("click", "rail-library", &["tooltip:Library"]),
        ("hover", "rail-home", &["tooltip:Home"]),
        ("hover", "rail-library", &["tooltip:Library"]),
    ];
    let shown: Vec<Vec<String>> = moves
        .iter()
        .map(|(op, id, _)| {
            match *op {
                "click" => shell.click(id),
                _ => shell.hover(id),
            };
            shell.advance_clock(Duration::from_millis(700));
            let dump = shell.dump();
            painted_like(&dump, "tooltip:")
                .into_iter()
                .chain(
                    card.iter()
                        .filter(|id| painted(&dump, id))
                        .map(|id| id.to_string()),
                )
                .collect()
        })
        .collect();
    let expected: Vec<Vec<String>> = moves
        .iter()
        .map(|(_, _, marks)| marks.iter().map(|m| m.to_string()).collect())
        .collect();
    j.guard(
        "each tile's own tooltip is painted, a clicked tile's too, and the Library tile beside an open project shows its sync card in place of one, with no stop off the rail",
        shown == expected,
        json!({ "shown": shown }),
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

    j.step(
        "the sidebar draws the owner's avatar, badged per repo, and a letter tile with no origin",
    );
    let (second, third) = io.handle().block_on(async {
        let mut import = async |repo: &Path| {
            let imported = j
                .call(
                    &client,
                    Request::ImportProject {
                        path: sandbox.as_given(repo).display().to_string(),
                        branch: None,
                        directory_name: None,
                        thoughts_dir: None,
                        profile: None,
                        bootstrap_user: None,
                    },
                )
                .await
                .expect("import_project");
            text(&imported, "/path")
        };
        (import(&tools).await, import(&cache).await)
    });
    let picture = format!("project-avatar:{project}");
    let pictures = [&project, &second, &third].map(|p| format!("project-avatar:{p}"));
    let badged = |d: &Value| {
        [(&project, "HA"), (&second, "HC"), (&third, "HC")]
            .iter()
            .all(|(path, initials)| badge(d, path, initials).is_some())
    };
    let tile = format!("project-avatar-letter:{folder_path}");
    let no_tile = format!("project-avatar-letter:{project}");
    let folder_badge = format!("project-avatar-badge:{folder_path}");
    let (drawn, d) = shell.wait(SETTLE, |d| {
        pictures.iter().all(|p| painted(d, p))
            && badged(d)
            && painted(d, &tile)
            && !painted(d, &no_tile)
            && painted_like(d, &folder_badge).is_empty()
    });
    let fetched = served.load(Ordering::SeqCst);
    j.guard(
        "the three GitHub projects show the owner's picture on one fetch, told apart by their initials; the folder project shows its letter and no badge",
        drawn && fetched == 1,
        json!({ "fetched": fetched, "avatars": avatar_ids(&d) }),
    );
    let (cli, cached) = (badge(&d, &second, "HC"), badge(&d, &third, "HC"));
    j.guard(
        "hyprlayer-cli and hyprlayer-cache share initials and a hashed colour, and their badges differ in colour",
        cli.is_some() && cached.is_some() && cli != cached,
        json!({ "hyprlayer-cli": cli, "hyprlayer-cache": cached }),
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

    j.step("the Icon page sets letters and a glyph, each at once");
    let server = io.handle().block_on(Server::start(&sandbox));
    let (back, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let path = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&path, window, cx));
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "psettings-nav:icon"));
    shell.click("psettings-nav:icon");
    let (opened, d) = shell.wait(SETTLE, |d| {
        painted(d, "psettings-icon") && painted(d, "icon-choice:owner")
    });
    j.guard(
        "with the server back, project settings list an Icon page that opens on the organization avatar",
        back && listed && opened && icon(&d)["choice"] == json!("owner"),
        json!({ "choice": icon(&d)["choice"], "kind": icon_kind(&d) }),
    );
    shell.click("icon-choice:letters");
    let letters = format!("project-icon-letters:{project}:HA:");
    let (lettered, d) = shell.wait(SETTLE, |d| {
        icon_kind(d) == "letters" && !painted_like(d, &letters).is_empty()
    });
    let default_tile = painted_like(&d, &letters);
    shell.click("icon-color:teal");
    let teal = format!("project-icon-letters:{project}:HA:teal");
    let title_teal = format!("titlebar-project-icon-letters:{project}:HA:teal");
    let (recoloured, d) = shell.wait(SETTLE, |d| {
        icon(d)["current"]["color"] == "teal" && painted(d, &teal) && painted(d, &title_teal)
    });
    j.guard(
        "Letters draws the repo's initials on its colour, and a swatch recolours the rail and title bar",
        lettered && recoloured && badge(&d, &project, "HA").is_none(),
        json!({ "default": default_tile, "kind": icon_kind(&d), "color": icon(&d)["current"]["color"] }),
    );
    shell.click("icon-choice:glyph");
    let (coded, _) = shell.wait(SETTLE, |d| {
        painted(d, &format!("project-icon-glyph:{project}:code"))
    });
    shell.click("icon-glyph:ship");
    let ship = format!("project-icon-glyph:{project}:ship");
    let (shipped, d) = shell.wait(SETTLE, |d| {
        icon(d)["current"]["glyph"] == "ship" && painted(d, &ship)
    });
    j.guard(
        "Icon starts on the code glyph and a pick changes it",
        coded && shipped,
        json!({ "kind": icon_kind(&d), "glyph": icon(&d)["current"]["glyph"] }),
    );

    j.step("Image refuses what isn't a PNG or JPEG, then crops a wide PNG to a 128-pixel square");
    let icons_dir = sandbox.app_data.join("project-icons");
    let gif = sandbox.home.join("icon.gif");
    std::fs::write(&gif, b"GIF89a\x01\x00\x01\x00\x00\x00\x00;").expect("write a gif");
    let fake = sandbox.home.join("notes.png");
    std::fs::write(&fake, "not an image\n").expect("write a text file named .png");
    shell.click("icon-choice:image");
    let (chooser, _) = shell.wait(SETTLE, |d| painted(d, "icon-image-choose"));
    let refuses = |shell: &mut Shell, file: &Path| {
        shell.click("icon-image-choose");
        shell.pick_paths(vec![file.to_path_buf()]);
        shell.wait(SETTLE, |d| {
            painted(d, "icon-error")
                && icon(d)["saving"] == json!(false)
                && icon(d)["errorCode"] == "project_icon_unsupported"
        })
    };
    let (gif_refused, gif_dump) = refuses(&mut shell, &gif);
    shell.click("icon-error:dismiss");
    let (fake_refused, d) = refuses(&mut shell, &fake);
    j.guard(
        "a GIF and a text file named .png are refused in the page, and the icon stays",
        chooser
            && gif_refused
            && fake_refused
            && icon(&d)["current"]["glyph"] == "ship"
            && painted(&d, &ship)
            && stored_icons(&icons_dir).is_empty(),
        json!({
            "gif": icon(&gif_dump)["error"],
            "fake": icon(&d)["error"],
            "kind": icon_kind(&d),
        }),
    );
    shell.click("icon-error:dismiss");
    let upload = |shell: &mut Shell| {
        shell.click("icon-image-choose");
        shell.pick_paths(vec![WIDE_PNG.into()]);
    };
    shell.link().stalled.store(true, Ordering::Relaxed);
    upload(&mut shell);
    let (held, during) = shell.wait(SETTLE, |d| icon(d)["uploading"] == json!(true));
    shell.click("icon-choice:letters");
    let clicked = shell.dump();
    shell.link().stalled.store(false, Ordering::Relaxed);
    let image = format!("project-icon-image:{project}");
    let (uploaded, d) = shell.wait(SETTLE, |d| {
        icon_kind(d) == "image" && icon(d)["saving"] == json!(false) && painted(d, &image)
    });
    j.guard(
        "while the image uploads the page reports it and a click on Letters does nothing; once it lands the page is free again",
        held
            && icon(&clicked)["uploading"] == json!(true)
            && icon(&clicked)["choice"] == "image"
            && icon_kind(&clicked) == "glyph"
            && uploaded
            && icon(&d)["uploading"] == json!(false),
        json!({
            "during": { "uploading": icon(&during)["uploading"], "choice": icon(&during)["choice"] },
            "clicked": { "uploading": icon(&clicked)["uploading"], "choice": icon(&clicked)["choice"] },
            "landed": { "uploading": icon(&d)["uploading"], "kind": icon_kind(&d) },
        }),
    );
    let stored = stored_icons(&icons_dir);
    j.guard(
        "the PNG is stored as one 128x128 PNG and drawn on the rail",
        uploaded && stored == [(128, 128)] && !painted(&d, "icon-error"),
        json!({ "kind": icon_kind(&d), "stored": stored }),
    );

    j.step("the organization avatar again deletes the stored image");
    shell.click("icon-choice:owner");
    let (owned, d) = shell.wait(SETTLE, |d| {
        icon_kind(d) == "owner" && badge(d, &project, "HA").is_some() && painted(d, &picture)
    });
    let left = stored_icons(&icons_dir);
    j.guard(
        "the tile is the badged avatar and no image is left on the server",
        owned && left.is_empty() && !painted(&d, &image),
        json!({ "kind": icon_kind(&d), "stored": left }),
    );

    j.step("an upload made over an icon that has since changed is refused, and the change stays");
    let rpc = server.client();
    let wide = B64.encode(std::fs::read(WIDE_PNG).expect("read the wide PNG"));
    let (set, refused, kept) = io.handle().block_on(async {
        let letters = ProjectIcon::Letters {
            color: TileColor::Green,
        };
        let set = rpc.set_project_icon(project.clone(), letters).await.is_ok();
        let refused = rpc
            .upload_project_icon(project.clone(), wide, ProjectIcon::Owner)
            .await
            .err()
            .map(|e| e.code);
        let kept = rpc
            .find_project(project.clone())
            .await
            .ok()
            .flatten()
            .map(|p| p.icon);
        (set, refused, kept)
    });
    let green = format!("project-icon-letters:{project}:HA:green");
    let (agreed, d) = shell.wait(SETTLE, |d| {
        icon_kind(d) == "letters" && icon(d)["choice"] == "letters" && painted(d, &green)
    });
    let left = stored_icons(&icons_dir);
    j.guard(
        "the server refuses the stale upload and keeps Letters, which the page and the rail both show",
        set && refused.as_deref() == Some("project_icon_stale")
            && kept == Some(ProjectIcon::Letters { color: TileColor::Green })
            && agreed
            && left.is_empty(),
        json!({
            "refused": refused,
            "kind": icon_kind(&d),
            "choice": icon(&d)["choice"],
            "stored": left,
        }),
    );

    j.step("an image icon survives a relaunch and a server restart");
    shell.click("icon-choice:image");
    shell.wait(SETTLE, |d| painted(d, "icon-image-choose"));
    upload(&mut shell);
    let (again, _) = shell.wait(SETTLE, |d| icon_kind(d) == "image" && painted(d, &image));
    shell.click("psettings-close");
    shell = shell.reopen(&io, &sandbox);
    let (relaunched, _) = shell.wait(SETTLE, |d| painted(d, &image));
    let mut server = server;
    let mut restarted = None;
    shell = shell.reopen_after(&io, &sandbox, |_| {
        let killed = io.handle().block_on(server.kill());
        restarted = Some((killed, io.handle().block_on(Server::start(&sandbox))));
    });
    let (killed, server) = restarted.expect("the server restarted");
    let (restored, d) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, &image)
    });
    j.guard(
        "the rail draws the image after the desktop relaunches and again after the server restarts",
        again && relaunched && killed && restored && stored_icons(&icons_dir) == [(128, 128)],
        json!({ "icons": painted_like(&d, "project-icon-") }),
    );

    j.step("a server without project icons hides the Icon page and draws the badged avatar");
    shell.link().hide_features(&["project_icons"]);
    shell = shell.reopen(&io, &sandbox);
    let (older, d) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, &picture) && badged(d)
    });
    let path = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&path, window, cx));
    let (settings, s) = shell.wait(SETTLE, |d| painted(d, "psettings-nav:scripts"));
    j.guard(
        "the stored image is not drawn, the three tiles keep their badges, and settings have no Icon page",
        older
            && settings
            && !painted(&d, &image)
            && !painted(&s, "psettings-nav:icon")
            && icon(&s)["available"] == json!(false),
        json!({ "avatars": avatar_ids(&d), "available": icon(&s)["available"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
