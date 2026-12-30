//! `DocPreviewTab` and `WorkstreamDocsPanel` through the GPUI workstream: the search palette opens
//! a doc in a preview tab, Edit switches it to the text editor and Done back, the composer's
//! "Attach from library" lists the project's docs and attaches them, and a memory file from the
//! Changes panel edits as a draft saved with `save_project_memory_file`, conflicts on a stale
//! mtime, and outlives its tab. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use hyprlayer_core::docs::parts::split;
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, mac, page, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const MEMORY: &str = "# Memory index\n\n- first\n";

/// The focused pane's active tab as (kind, key, its view's dump).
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
                t["key"].as_str().unwrap_or_default().to_string(),
                t["view"].clone(),
            )
        })
        .unwrap_or_default()
}

fn doc_view(dump: &Value) -> Value {
    match active(dump) {
        (kind, _, view) if kind == "doc" => view,
        _ => Value::Null,
    }
}

fn shown(dump: &Value) -> String {
    doc_view(dump)["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn mode(dump: &Value) -> Value {
    doc_view(dump)["mode"].clone()
}

/// Every tab in every pane as (kind, key, title).
fn all_tabs(dump: &Value) -> Vec<(String, String, String)> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().cloned().unwrap_or_default())
        .map(|t| {
            let s = |k: &str| t[k].as_str().unwrap_or_default().to_string();
            (s("kind"), s("key"), s("title"))
        })
        .collect()
}

fn composer(dump: &Value) -> Value {
    match active(dump) {
        (kind, _, view) if kind == "session" => {
            let c = &view["composer"];
            if c.is_null() {
                view["session"]["composer"].clone()
            } else {
                c.clone()
            }
        }
        _ => Value::Null,
    }
}

fn panel(dump: &Value) -> Value {
    composer(dump)["library"].clone()
}

fn panel_ids(dump: &Value) -> Vec<String> {
    panel(dump)["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect()
}

fn attached(dump: &Value) -> Vec<(String, String)> {
    composer(dump)["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let s = |k: &str| a[k].as_str().unwrap_or_default().to_string();
            (s("path"), s("name"))
        })
        .collect()
}

fn save_chord() -> &'static str {
    if mac() { "cmd-s" } else { "ctrl-s" }
}

fn end_chord() -> &'static str {
    if mac() { "cmd-down" } else { "ctrl-end" }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn body(content: &str) -> String {
    split(content).body(content).to_string()
}

fn block(content: &str) -> Option<String> {
    split(content).block.map(str::to_string)
}

/// `ensure_not_stale` can't tell two writes inside one millisecond apart.
fn distinct_mtime() {
    std::thread::sleep(Duration::from_millis(20));
}

fn type_at_end(shell: &mut Shell, typed: &str) {
    shell.click("doc-tab-editor");
    shell.key(end_chord());
    shell.type_text(typed);
}

/// Opens the palette, searches `query` and picks the doc result for `id`.
fn palette_pick(shell: &mut Shell, query: &str, id: &str) -> bool {
    let (_, handled) = shell.chord("search.open");
    shell.wait(SETTLE, |d| painted(d, "search"));
    shell.type_text(query);
    let hit = format!("search:doc:{id}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &hit));
    handled && listed && shell.click(&hit)
}

async fn create(
    client: &RpcClient,
    j: &mut Journey,
    project: &str,
    kind: &str,
    title: &str,
) -> String {
    let created = j
        .call(
            client,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.to_string()),
                    scope: "shared".into(),
                    doc_type: kind.into(),
                    title: title.into(),
                    date: "2026-01-01".into(),
                    ticket: None,
                    tags: vec![],
                },
            },
        )
        .await
        .expect("create_doc");
    text(&created, "/id")
}

#[test]
fn gpui_doc_preview() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_doc_preview", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let (ws, plan, note, memory) = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &project, "Preview").await;
        let ws = text(&view, "/item/id");
        let plan = create(&client, &mut j, &project, "plan", "Preview plan").await;
        let note = create(&client, &mut j, &project, "note", "Other note").await;
        let listed = j
            .call(&client, Request::ListProjectMemory { id: ws.clone() })
            .await
            .expect("list_project_memory");
        let dir = text(&listed, "/dir");
        std::fs::create_dir_all(&dir).expect("make the memory dir");
        let memory = Path::new(&dir).join("MEMORY.md");
        std::fs::write(&memory, MEMORY).expect("seed a memory file");
        j.alias(&dir, "$MEMORY_DIR");
        (ws, plan, note, memory)
    });
    j.alias(&plan, "$PLAN");
    j.alias(&note, "$NOTE");
    let memory_path = memory.display().to_string();
    let plan_path = Path::new(&plan).to_path_buf();
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 1000.0);
    shell.wait(SETTLE, |d| painted(d, &format!("projects:{project}")));
    shell.click(&format!("projects:{project}"));
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.wait(SETTLE, |d| page(d) == "workstream");

    j.step("the search palette opens a doc in a preview tab");
    let on_disk = read(&plan_path);
    let picked = palette_pick(&mut shell, "Preview plan", &plan);
    let (previewed, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("preview") && doc_view(d)["loaded"] == json!(true)
    });
    let (kind, key, _) = active(&d);
    let title = all_tabs(&d)
        .into_iter()
        .find(|(k, key, _)| k == "doc" && *key == plan)
        .map(|(_, _, t)| t);
    j.guard(
        "the doc result opens a doc tab keyed by the doc, titled by it",
        picked
            && previewed
            && kind == "doc"
            && key == plan
            && title.as_deref() == Some("Preview plan"),
        json!({ "kind": kind, "title": title }),
    );
    j.guard(
        "the preview shows the frontmatter card and the rendered body, read-only",
        doc_view(&d)["source"] == json!("doc")
            && shown(&d) == body(&on_disk)
            && painted(&d, "doc-tab-card")
            && painted(&d, "doc-tab-body")
            && painted(&d, "doc-tab-edit")
            && !painted(&d, "doc-tab-editor")
            && doc_view(&d)["card"]["type"] == json!("plan"),
        json!({ "source": doc_view(&d)["source"], "card": doc_view(&d)["card"]["type"] }),
    );
    let again = palette_pick(&mut shell, "Preview plan", &plan);
    let d = shell.dump();
    let copies = all_tabs(&d)
        .iter()
        .filter(|(k, key, _)| k == "doc" && *key == plan)
        .count();
    j.guard(
        "picking it again focuses the same tab",
        again && copies == 1 && active(&d).1 == plan,
        json!({ "copies": copies }),
    );

    j.step("Edit switches to the text editor, a save persists, and Done returns to the preview");
    shell.click("doc-tab-edit");
    let (editing, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("edit")
            && doc_view(d)["dirty"] == json!(false)
            && painted(d, "doc-tab-editor")
    });
    j.guard(
        "Edit shows the editor on the doc's body, clean",
        editing && shown(&d) == body(&on_disk) && painted(&d, "doc-tab-done"),
        json!({ "status": doc_view(&d)["status"] }),
    );
    type_at_end(&mut shell, "PREVIEW_EDIT");
    let d = shell.dump();
    j.guard(
        "typing makes the buffer unsaved",
        shown(&d).ends_with("PREVIEW_EDIT") && doc_view(&d)["status"] == json!("Unsaved"),
        json!({ "status": doc_view(&d)["status"] }),
    );
    let handled = shell.key(save_chord());
    let (saved, _) = shell.wait(SETTLE, |d| {
        doc_view(d)["dirty"] == json!(false) && doc_view(d)["saving"] == json!(false)
    });
    let after = read(&plan_path);
    j.guard(
        "the save chord writes the body and leaves the frontmatter's bytes alone",
        handled
            && saved
            && body(&after) == format!("{}PREVIEW_EDIT", body(&on_disk))
            && block(&after) == block(&on_disk),
        json!({ "handled": handled, "saved": saved }),
    );
    shell.click("doc-tab-done");
    let (back, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("preview") && shown(d) == body(&after)
    });
    j.guard(
        "Done returns to the preview, which shows the saved body",
        back && painted(&d, "doc-tab-body") && !painted(&d, "doc-tab-editor"),
        json!({ "mode": mode(&d) }),
    );

    j.step("Done keeps an unsaved buffer, and Edit resumes it after the file changes on disk");
    shell.click("doc-tab-edit");
    shell.wait(SETTLE, |d| {
        mode(d) == json!("edit") && painted(d, "doc-tab-editor")
    });
    type_at_end(&mut shell, "HELD_EDIT");
    shell.click("doc-tab-done");
    let (left, d) = shell.wait(SETTLE, |d| mode(d) == json!("preview"));
    let previewed = left && shown(&d) == body(&after);
    distinct_mtime();
    std::fs::write(&plan_path, format!("{after}\nOUTSIDE")).expect("write the plan");
    shell.click("doc-tab-edit");
    let (resumed, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("edit") && shown(d).ends_with("HELD_EDIT")
    });
    j.guard(
        "the preview shows the disk's body, and Edit resumes the unsaved buffer",
        previewed && resumed && doc_view(&d)["status"] == json!("Unsaved"),
        json!({ "previewed": previewed, "resumed": resumed, "status": doc_view(&d)["status"] }),
    );
    shell.click("doc-tab-done");
    shell.wait(SETTLE, |d| mode(d) == json!("preview"));

    j.step("the composer's Attach from library lists the project's docs and attaches them");
    let d = shell.dump();
    let agent = d["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|p| {
            let tab = p["tabs"]
                .as_array()?
                .iter()
                .find(|t| t["kind"] == json!("session"))?;
            Some(format!("tab:{}:{}", p["id"], tab["id"]))
        })
        .unwrap_or_default();
    shell.click(&agent);
    shell.wait(SETTLE, |d| painted(d, "composer:attach"));
    shell.click("composer:attach");
    let (row_shown, _) = shell.wait(SETTLE, |d| painted(d, "composer:attach:library"));
    shell.click("composer:attach:library");
    let (listed, d) = shell.wait(SETTLE, |d| painted(d, "ws-docs") && panel_ids(d).len() == 2);
    let mut ids = panel_ids(&d);
    ids.sort();
    let mut want = vec![plan.clone(), note.clone()];
    want.sort();
    j.guard(
        "the menu offers the library, and the dialog lists both project docs",
        row_shown && listed && ids == want && painted(&d, "ws-docs-target"),
        json!({ "count": ids.len(), "target": panel(&d)["target"] }),
    );
    shell.click(&format!("ws-docs-attach:{plan}"));
    let (on, d) = shell.wait(SETTLE, |d| attached(d).iter().any(|(p, _)| *p == plan));
    let named = attached(&d)
        .into_iter()
        .find(|(p, _)| *p == plan)
        .map(|(_, n)| n);
    j.guard(
        "Attach adds the doc to the composer as a file chip named for it",
        on && named.as_deref() == Some("preview-plan")
            && panel(&d)["rows"].as_array().is_some_and(|r| {
                r.iter()
                    .any(|r| r["id"] == json!(plan) && r["attached"] == json!(true))
            }),
        json!({ "name": named }),
    );
    shell.click(&format!("ws-docs-attach:{plan}"));
    let (off, _) = shell.wait(SETTLE, |d| attached(d).is_empty());
    j.guard("Detach takes it off again", off, json!({}));
    shell.fill("ws-docs-search", "Other");
    let (filtered, d) = shell.wait(SETTLE, |d| panel_ids(d) == vec![note.clone()]);
    j.guard(
        "three letters of text search the project's docs",
        filtered,
        json!({ "rows": panel_ids(&d).len() }),
    );
    shell.click(&format!("ws-docs-attach:{note}"));
    shell.key("escape");
    let (closed, d) = shell.wait(SETTLE, |d| !painted(d, "ws-docs"));
    j.guard(
        "closing the dialog keeps the attachment",
        closed && attached(&d) == vec![(note.clone(), "other-note".to_string())],
        json!({ "attached": attached(&d).len() }),
    );

    j.step(
        "a memory file opens in preview, and Edit saves a draft through save_project_memory_file",
    );
    shell.click("changes-memory");
    let file_row = format!("changes-memory-file:{memory_path}");
    shell.wait(SETTLE, |d| painted(d, &file_row));
    shell.click(&file_row);
    let (opened, d) = shell.wait(SETTLE, |d| {
        doc_view(d)["source"] == json!("memory")
            && mode(d) == json!("preview")
            && painted(d, "doc-tab-edit")
    });
    j.guard(
        "the memory file previews with an Edit button",
        opened && shown(&d) == MEMORY && painted(&d, "doc-tab-body"),
        json!({ "source": doc_view(&d)["source"] }),
    );
    shell.click("doc-tab-edit");
    let (drafting, d) = shell.wait(SETTLE, |d| mode(d) == json!("memoryEdit"));
    j.guard(
        "Edit starts a draft whose Save waits for a change",
        drafting
            && shown(&d) == MEMORY
            && doc_view(&d)["canSave"] == json!(false)
            && painted(&d, "doc-tab-cancel")
            && painted(&d, "doc-tab-save"),
        json!({ "canSave": doc_view(&d)["canSave"] }),
    );
    type_at_end(&mut shell, "MEMORY_EDIT");
    let d = shell.dump();
    let can = doc_view(&d)["canSave"] == json!(true);
    shell.right_click("doc-tab-save");
    let (save_menu, _) = shell.wait(Duration::from_secs(2), |d| painted(d, "menu:split:right"));
    shell.key("escape");
    shell.next_frames(2);
    shell.right_click("doc-tab-cancel");
    let (cancel_menu, _) = shell.wait(Duration::from_secs(2), |d| painted(d, "menu:split:right"));
    shell.key("escape");
    shell.next_frames(2);
    j.guard(
        "right-clicking Save or Cancel in a doc tab opens the pane context menu",
        save_menu && cancel_menu,
        json!({ "saveMenu": save_menu, "cancelMenu": cancel_menu }),
    );
    let _ = shell
        .window
        .update(&mut shell.cx, |_, window, cx| window.blur(cx));
    shell.cx.run_until_parked();
    let mut ring_on_tab = false;
    for _ in 0..24 {
        shell.press_key("tab");
        shell.release("tab");
        shell.dump();
        let has_ring = shell.cx.read(|cx| {
            hyprlayer_ui::track::Tracker::find(cx, "doc-tab-save")
                .and_then(|b| hyprlayer_ui::track::Tracker::focus_ring_at(cx, b.center()))
                .is_some()
        });
        if has_ring {
            ring_on_tab = true;
            break;
        }
    }
    shell.click("doc-tab-editor");
    shell.dump();
    let ring_after_mouse = shell.cx.read(|cx| {
        hyprlayer_ui::track::Tracker::find(cx, "doc-tab-save")
            .and_then(|b| hyprlayer_ui::track::Tracker::focus_ring_at(cx, b.center()))
            .is_some()
    });
    j.guard(
        "keyboard focus draws a ring on the straight accent Save button and mouse click shows none",
        ring_on_tab && !ring_after_mouse,
        json!({ "ringOnTab": ring_on_tab, "ringAfterMouse": ring_after_mouse }),
    );
    shell.click("doc-tab-save");
    let (committed, d) = shell.wait(SETTLE, |d| mode(d) == json!("preview"));
    let written = read(&memory);
    j.guard(
        "Save writes the draft and returns to the preview",
        can && committed && written == format!("{MEMORY}MEMORY_EDIT") && shown(&d) == written,
        json!({ "mode": mode(&d) }),
    );

    j.step("a stale mtime refuses the save, and Reload from disk reseeds the draft");
    shell.click("doc-tab-edit");
    shell.wait(SETTLE, |d| mode(d) == json!("memoryEdit"));
    type_at_end(&mut shell, "STALE");
    distinct_mtime();
    let outside = format!("{written}\nEXTERNAL\n");
    std::fs::write(&memory, &outside).expect("write the memory file");
    shell.click("doc-tab-save");
    let (refused, d) = shell.wait(SETTLE, |d| doc_view(d)["error"]["code"].is_string());
    j.guard(
        "the save meets doc_conflict, keeps the draft and offers Reload",
        refused
            && doc_view(&d)["error"]["code"] == json!("doc_conflict")
            && doc_view(&d)["conflict"] == json!(true)
            && shown(&d).ends_with("STALE")
            && painted(&d, "doc-tab-reload")
            && read(&memory) == outside,
        json!({ "code": doc_view(&d)["error"]["code"] }),
    );
    shell.click("doc-tab-reload");
    let (reseeded, d) = shell.wait(SETTLE, |d| shown(d) == outside);
    j.guard(
        "Reload re-reads the file into the draft, still editing, the error gone",
        reseeded && mode(&d) == json!("memoryEdit") && doc_view(&d)["error"].is_null(),
        json!({ "mode": mode(&d) }),
    );

    j.step("a memory draft outlives its tab, and Cancel drops it");
    type_at_end(&mut shell, "KEPT");
    let (_, closed) = shell.chord("tab.close");
    shell.wait(SETTLE, |d| active(d).0 != "doc");
    shell.click(&file_row);
    let (restored, d) = shell.wait(SETTLE, |d| mode(d) == json!("memoryEdit"));
    j.guard(
        "reopening the file restores the draft in edit",
        closed && restored && shown(&d) == format!("{outside}KEPT"),
        json!({ "mode": mode(&d) }),
    );
    shell.click("doc-tab-cancel");
    let (dropped, d) = shell.wait(SETTLE, |d| mode(d) == json!("preview"));
    j.guard(
        "Cancel drops the draft and leaves the file alone",
        dropped && shown(&d) == outside && read(&memory) == outside,
        json!({ "mode": mode(&d) }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
