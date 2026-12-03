//! `doc_round_trip`'s and `doc_concurrency`'s editor steps through the GPUI doc tab: a plan opened
//! from the changes sidebar in its preview, edited, typed into and saved with the chord, an
//! outside write met as a conflict that keeps the buffer, Reload, an outside edit adopted while
//! clean, a dirty buffer kept across its tab closing, and Done back to the preview while the
//! buffer waits for the next Edit. The Library's own editor leaves that buffer alone, as Tauri's
//! `useDocSave` does. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use hyprlayer_core::docs::parts::split;
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{mac, page, painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);

/// The focused pane's active tab as (kind, its view's dump).
fn active(dump: &Value) -> (String, Value) {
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
                t["view"].clone(),
            )
        })
        .unwrap_or_default()
}

fn doc_view(dump: &Value) -> Value {
    match active(dump) {
        (kind, view) if kind == "doc" => view,
        _ => Value::Null,
    }
}

fn mode(dump: &Value) -> Value {
    doc_view(dump)["mode"].clone()
}

fn shown_text(dump: &Value) -> String {
    doc_view(dump)["text"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn save_chord() -> &'static str {
    if mac() {
        "cmd-s"
    } else {
        "ctrl-s"
    }
}

/// The editor's move-to-end binding.
fn end_chord() -> &'static str {
    if mac() {
        "cmd-down"
    } else {
        "ctrl-end"
    }
}

fn frontmatter(content: &str) -> Option<String> {
    split(content).block.map(str::to_string)
}

fn body(content: &str) -> String {
    split(content).body(content).to_string()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// `ensure_not_stale` can't tell two writes inside one millisecond apart.
fn distinct_mtime() {
    std::thread::sleep(Duration::from_millis(20));
}

/// Focuses the editor at the end of its text and types `typed` there.
fn type_at_end(shell: &mut Shell, typed: &str) {
    shell.click("doc-tab-editor");
    shell.key(end_chord());
    shell.type_text(typed);
}

#[test]
fn gpui_docs() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_docs", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

    j.step("a plan attached to the workstream opens in a doc tab from the changes sidebar");
    let (ws, id, abs, listed) = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &project, "Docs").await;
        let ws = text(&view, "/item/id");
        let created = j
            .call(
                &client,
                Request::CreateDoc {
                    input: CreateDocumentRequest {
                        project_repo_path: Some(project.clone()),
                        scope: "project".into(),
                        doc_type: "plan".into(),
                        title: "GPUI editor plan".into(),
                        date: "2026-01-01".into(),
                        ticket: None,
                        tags: vec![],
                    },
                },
            )
            .await
            .expect("create_doc");
        let id = text(&created, "/id");
        let abs = text(
            &j.call(&client, Request::ResolveDocPath { id: id.clone() })
                .await
                .expect("resolve_doc_path"),
            "",
        );
        j.call(
            &client,
            Request::AttachWorkstreamDoc {
                id: ws.clone(),
                doc_path: abs.clone(),
                role: "plan".into(),
            },
        )
        .await
        .expect("attach_workstream_doc");
        let listed = j
            .call(&client, Request::ListWorkstreamDocs { id: ws.clone() })
            .await
            .expect("list_workstream_docs");
        (ws, id, abs, text(&listed, "/0/docPath"))
    });
    j.alias(&id, "$DOC");
    j.alias(&abs, "$DOC_PATH");
    j.alias(&listed, "$DOC_PATH");
    let abs = Path::new(&abs).to_path_buf();
    let mut shell = Shell::open(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, &format!("projects:{project}")));
    shell.click(&format!("projects:{project}"));
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let card = format!("changes-doc:{listed}");
    let (listed_card, _) = shell.wait(SETTLE, |d| page(d) == "workstream" && painted(d, &card));
    j.guard(
        "the sidebar's Documents card lists the attached plan",
        listed_card,
        json!({}),
    );
    shell.click(&card);
    let on_disk = read(&abs);
    let (opened, d) = shell.wait(SETTLE, |d| doc_view(d)["loaded"] == json!(true));
    let title = d["shell"]["tabs"]["panes"][0]["tabs"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["kind"] == json!("doc")))
        .map(|t| t["title"].clone());
    j.guard(
        "the tab shows the body alone, titled by its frontmatter, clean",
        opened
            && shown_text(&d) == body(&on_disk)
            && doc_view(&d)["dirty"] == json!(false)
            && title == Some(json!("GPUI editor plan")),
        json!({ "title": title, "status": doc_view(&d)["status"] }),
    );
    shell.click("doc-tab-edit");
    let (editing, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("edit") && doc_view(d)["loaded"] == json!(true)
    });
    j.guard(
        "it opens in the preview, and Edit puts the same body in the editor, clean",
        opened
            && editing
            && shown_text(&d) == body(&on_disk)
            && doc_view(&d)["dirty"] == json!(false),
        json!({ "status": doc_view(&d)["status"] }),
    );

    j.step("typing and the save chord write the body, leaving the frontmatter's bytes alone");
    type_at_end(&mut shell, "GPUI_EDIT");
    let d = shell.dump();
    let expected = format!("{}GPUI_EDIT", body(&on_disk));
    j.guard(
        "the typed text lands at the end and the buffer reads unsaved",
        shown_text(&d) == expected && doc_view(&d)["status"] == json!("Unsaved"),
        json!({ "status": doc_view(&d)["status"] }),
    );
    let handled = shell.key(save_chord());
    let (saved, d) = shell.wait(SETTLE, |d| {
        doc_view(d)["dirty"] == json!(false) && doc_view(d)["saving"] == json!(false)
    });
    let after = read(&abs);
    let fresh = io
        .handle()
        .block_on(j.call(&client, Request::GetDoc { id: id.clone() }))
        .expect("get_doc");
    j.guard(
        "the chord saves, and the status flashes Saved",
        handled && saved && doc_view(&d)["status"] == json!("Saved"),
        json!({ "handled": handled, "status": doc_view(&d)["status"] }),
    );
    j.guard(
        "the file and get_doc carry the new body under the same frontmatter bytes",
        body(&after) == expected
            && frontmatter(&after) == frontmatter(&on_disk)
            && text(&fresh, "/body") == expected,
        json!({
            "body": body(&after) == expected,
            "frontmatter": frontmatter(&after) == frontmatter(&on_disk),
            "get_doc": text(&fresh, "/body") == expected,
        }),
    );

    j.step("an outside write to a dirty buffer refuses the save and keeps the buffer");
    type_at_end(&mut shell, "GPUI_DIRTY");
    distinct_mtime();
    std::fs::write(&abs, format!("{after}\nEXTERNAL_EDIT\n")).expect("write the doc");
    shell.key(save_chord());
    let (refused, d) = shell.wait(SETTLE, |d| {
        doc_view(d)["error"]["code"] == json!("doc_conflict")
    });
    let disk = read(&abs);
    j.guard(
        "the save meets doc_conflict with its remedy and a Reload button",
        refused && doc_view(&d)["error"]["remedy"].is_string() && painted(&d, "doc-tab-reload"),
        json!({ "error": doc_view(&d)["error"]["code"] }),
    );
    j.guard(
        "the buffer keeps its edit and the outside write survives",
        shown_text(&d).ends_with("GPUI_DIRTY")
            && doc_view(&d)["dirty"] == json!(true)
            && disk.contains("EXTERNAL_EDIT")
            && !disk.contains("GPUI_DIRTY"),
        json!({ "dirty": doc_view(&d)["dirty"], "kept": shown_text(&d).ends_with("GPUI_DIRTY") }),
    );

    j.step("Reload from disk replaces the buffer with the file");
    shell.click("doc-tab-reload");
    let (reloaded, d) = shell.wait(SETTLE, |d| {
        shown_text(d) == body(&disk) && doc_view(d)["dirty"] == json!(false)
    });
    j.guard(
        "the buffer reads the file's body, clean, and the error clears",
        reloaded && doc_view(&d)["error"].is_null() && !painted(&d, "doc-tab-reload"),
        json!({ "error": doc_view(&d)["error"] }),
    );

    j.step("an outside edit to a clean buffer is adopted");
    distinct_mtime();
    let edited = format!("{disk}EXTERNAL_TWO\n");
    std::fs::write(&abs, &edited).expect("write the doc");
    let (adopted, d) = shell.wait(SETTLE, |d| shown_text(d) == body(&edited));
    j.guard(
        "the index update brings the new body in, still clean",
        adopted && doc_view(&d)["dirty"] == json!(false),
        json!({ "dirty": doc_view(&d)["dirty"] }),
    );

    j.step("a dirty buffer outlives its tab");
    type_at_end(&mut shell, "GPUI_KEPT");
    let (_, closed) = shell.chord("tab.close");
    let (gone, _) = shell.wait(SETTLE, |d| active(d).0 != "doc");
    shell.click(&card);
    let (back, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("edit") && doc_view(d)["loaded"] == json!(true)
    });
    j.guard(
        "reopening the doc goes straight to the editor, restoring the unsaved edit over the same base",
        closed
            && gone
            && back
            && shown_text(&d) == format!("{}GPUI_KEPT", body(&edited))
            && doc_view(&d)["dirty"] == json!(true),
        json!({ "status": doc_view(&d)["status"] }),
    );

    j.step("Done returns to the rendered preview, and the next Edit brings the unsaved edit back");
    shell.click("doc-tab-done");
    let (previewed, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("preview") && shown_text(d) == body(&edited)
    });
    j.guard(
        "the preview shows the file, not the unsaved buffer",
        previewed && painted(&d, "doc-tab-body") && !painted(&d, "doc-tab-editor"),
        json!({ "dirty": doc_view(&d)["dirty"] }),
    );
    shell.click("doc-tab-edit");
    let (kept, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("edit") && doc_view(d)["loaded"] == json!(true)
    });
    j.guard(
        "Edit restores the buffer, still unsaved",
        kept && shown_text(&d) == format!("{}GPUI_KEPT", body(&edited))
            && doc_view(&d)["dirty"] == json!(true),
        json!({ "status": doc_view(&d)["status"] }),
    );

    j.step("the Library opens the doc from disk and leaves the closed tab's buffer to the tab");
    let (_, closed) = shell.chord("tab.close");
    shell.wait(SETTLE, |d| active(d).0 != "doc");
    shell.click("rail-library");
    let doc_row = format!("library-row:{id}");
    shell.wait(SETTLE, |d| painted(d, &doc_row));
    shell.click(&doc_row);
    let (shown, d) = shell.wait(SETTLE, |d| {
        let detail = &d["shell"]["library"]["detail"];
        detail["id"] == json!(id) && detail["loaded"] == json!(true)
    });
    let detail = &d["shell"]["library"]["detail"];
    j.guard(
        "the Library's detail shows the file, clean",
        closed
            && shown
            && detail["dirty"] == json!(false)
            && detail["text"]
                .as_str()
                .is_some_and(|t| !t.contains("GPUI_KEPT")),
        json!({ "dirty": detail["dirty"] }),
    );
    shell.nav(|n, _, cx| n.go(Route::workstream(&project, &ws), cx));
    shell.wait(SETTLE, |d| page(d) == "workstream" && painted(d, &card));
    shell.click(&card);
    let (kept, d) = shell.wait(SETTLE, |d| {
        mode(d) == json!("edit") && doc_view(d)["loaded"] == json!(true)
    });
    j.guard(
        "reopening the tab still restores the unsaved edit",
        kept && shown_text(&d) == format!("{}GPUI_KEPT", body(&edited))
            && doc_view(&d)["dirty"] == json!(true),
        json!({ "mode": mode(&d), "dirty": doc_view(&d)["dirty"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
