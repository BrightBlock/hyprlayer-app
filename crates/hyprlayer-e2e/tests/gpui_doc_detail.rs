//! `DocDetail` through the GPUI Library: a doc's rendered preview and contents, mark-read on open,
//! raw frontmatter, property and related edits saved with `save_doc_parts`, the body edited in the
//! shared text editor, an mtime conflict and Reload, the unsaved-changes prompt (on switching docs
//! and on leaving the Library), and the selected
//! doc remembered across a relaunch. Needs `--features gpui`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_core::docs::parts::split;
use hyprlayer_core::index::indexer::{SortKey, ThoughtQuery};
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, mac, page, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);

const DETAIL: &str = "---
title: Detail doc
type: plan
status: draft
author: demo
tags:
  - gpui
related:
  - linked-doc
  - https://example.com/spec
  - missing-doc
---

# Detail doc

Intro with a [link](https://example.com/intro).

## Overview

- first item
- second item

| Col | Val |
| --- | --- |
| a | 1 |

### Details

```rust
fn main() {}
```

```python
print(\"hi\")
```

## Notes

Closing words.
";

fn linked(title: &str) -> String {
    format!("---\ntitle: {title}\ntype: note\nstatus: active\n---\n\n{title} body.\n")
}

fn library(dump: &Value) -> &Value {
    &dump["shell"]["library"]
}

fn detail(dump: &Value) -> &Value {
    &library(dump)["detail"]
}

fn field<'a>(dump: &'a Value, key: &str) -> &'a Value {
    &detail(dump)["fields"][key]
}

/// The open doc is `id`, read and showing.
fn showing(dump: &Value, id: &str) -> bool {
    detail(dump)["id"] == json!(id) && detail(dump)["loaded"] == json!(true)
}

fn clean(dump: &Value) -> bool {
    detail(dump)["dirty"] == json!(false) && detail(dump)["saving"] == json!(false)
}

fn row<'a>(dump: &'a Value, id: &str) -> &'a Value {
    library(dump)["list"]["rows"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["id"].as_str() == Some(id)))
        .unwrap_or(&Value::Null)
}

fn related(dump: &Value, raw: &str) -> Value {
    detail(dump)["related"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["raw"].as_str() == Some(raw)))
        .cloned()
        .unwrap_or(Value::Null)
}

fn picker_ids(dump: &Value) -> Vec<String> {
    detail(dump)["picker"]["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str().map(str::to_string))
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

fn block(content: &str) -> Option<String> {
    split(content).block.map(str::to_string)
}

fn body(content: &str) -> String {
    split(content).body(content).to_string()
}

/// `ensure_not_stale` can't tell two writes inside one millisecond apart.
fn distinct_mtime() {
    std::thread::sleep(Duration::from_millis(20));
}

async fn indexed(client: &RpcClient, want: &[&str]) -> Option<Vec<(String, String)>> {
    let deadline = tokio::time::Instant::now() + SETTLE;
    loop {
        let query = ThoughtQuery {
            sort: SortKey::Title,
            limit: Some(100),
            ..ThoughtQuery::default()
        };
        if let Ok(result) = client.query_docs(query).await {
            let found: Vec<(String, String)> = result
                .items
                .iter()
                .filter_map(|d| d.fm.title.clone().map(|t| (t, d.id.clone())))
                .filter(|(t, _)| want.contains(&t.as_str()))
                .collect();
            if found.len() == want.len() {
                return Some(found);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[test]
fn gpui_doc_detail() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_doc_detail", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

    let (shared, ids) = io.handle().block_on(async {
        let seed = j
            .call(
                &client,
                Request::CreateDoc {
                    input: CreateDocumentRequest {
                        project_repo_path: Some(project.clone()),
                        scope: "shared".into(),
                        doc_type: "note".into(),
                        title: "Seed".into(),
                        date: "2026-01-01".into(),
                        ticket: None,
                        tags: vec![],
                    },
                },
            )
            .await
            .expect("create_doc");
        let resolved = j
            .call(
                &client,
                Request::ResolveDocPath {
                    id: text(&seed, "/id"),
                },
            )
            .await
            .expect("resolve_doc_path");
        let shared = PathBuf::from(text(&resolved, ""))
            .ancestors()
            .nth(2)
            .expect("<shared>/<type>/<file>")
            .to_path_buf();
        for (file, content) in [
            ("plans/detail-doc.md", DETAIL.to_string()),
            ("notes/linked-doc.md", linked("Linked doc")),
            ("notes/picker-target.md", linked("Picker target")),
        ] {
            let path = shared.join(file);
            std::fs::create_dir_all(path.parent().expect("a type dir")).expect("make the dir");
            std::fs::write(&path, content).expect("write a seed doc");
        }
        let ids = indexed(&client, &["Detail doc", "Linked doc", "Picker target"])
            .await
            .expect("every seed doc is indexed");
        // A doc written before the root's first-index baseline reads as read, so set it plainly.
        let detail = ids
            .iter()
            .find(|(t, _)| t == "Detail doc")
            .expect("detail doc");
        j.call(
            &client,
            Request::MarkDocUnread {
                id: detail.1.clone(),
            },
        )
        .await
        .expect("mark_doc_unread");
        (shared, ids)
    });
    let id_of = |title: &str| {
        ids.iter()
            .find(|(t, _)| t == title)
            .map(|(_, id)| id.clone())
            .expect("a seeded title")
    };
    let (doc, linked_id, target) = (
        id_of("Detail doc"),
        id_of("Linked doc"),
        id_of("Picker target"),
    );
    j.alias(&doc, "$DETAIL");
    j.alias(&linked_id, "$LINKED");
    j.alias(&target, "$TARGET");
    let path = shared.join("plans/detail-doc.md");
    // An origin on the thoughts repo, so the open doc has a web URL (`file_web_url`). The
    // `.invalid` host never resolves, so a sync's fetch or push reaches no network.
    let remote = std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://github.invalid/acme/thoughts.git",
        ])
        .current_dir(&shared)
        .status()
        .expect("run git");
    assert!(remote.success(), "add the thoughts repo's origin");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 1400.0);
    shell.wait(SETTLE, |d| painted(d, "rail-library"));
    shell.click("rail-library");
    let doc_row = format!("library-row:{doc}");
    let (listed, d) = shell.wait(SETTLE, |d| painted(d, &doc_row));
    let was_unread = listed && row(&d, &doc)["unread"] == json!(true);

    j.step("opening a doc renders its body, lists its contents and marks it read");
    shell.click(&doc_row);
    let (rendered, d) = shell.wait(SETTLE, |d| {
        showing(d, &doc) && !detail(d)["preview"]["headings"].is_null()
    });
    j.guard(
        "the preview renders the headings at their levels, without their marks",
        rendered
            && detail(&d)["preview"]["headings"]
                == json!([
                    { "level": 1, "text": "Detail doc" },
                    { "level": 2, "text": "Overview" },
                    { "level": 3, "text": "Details" },
                    { "level": 2, "text": "Notes" },
                ]),
        json!({ "headings": detail(&d)["preview"]["headings"] }),
    );
    j.guard(
        "both fenced blocks render as code with their languages",
        detail(&d)["preview"]["code"]
            == json!([
                { "lang": "rust", "text": "fn main() {}" },
                { "lang": "python", "text": "print(\"hi\")" },
            ]),
        json!({ "code": detail(&d)["preview"]["code"] }),
    );
    j.guard(
        "the rail's contents list the ## to #### headings, and the header shows the path",
        painted(&d, "doc-rail")
            && detail(&d)["contents"]
                == json!([
                    { "level": 2, "text": "Overview" },
                    { "level": 3, "text": "Details" },
                    { "level": 2, "text": "Notes" },
                ])
            && detail(&d)["relPath"]
                .as_str()
                .is_some_and(|p| p.ends_with("plans/detail-doc.md")),
        json!({ "contents": detail(&d)["contents"], "mode": detail(&d)["mode"] }),
    );
    let (marked, d) = shell.wait(SETTLE, |d| row(d, &doc)["unread"] == json!(false));
    let server_read = io
        .handle()
        .block_on(client.query_docs(ThoughtQuery {
            unread_only: true,
            ..ThoughtQuery::default()
        }))
        .map(|r| r.items.iter().all(|i| i.id != doc))
        .unwrap_or(false);
    j.guard(
        "the unread doc is marked read on open, in the list and on the server",
        was_unread && marked && server_read,
        json!({ "unread": row(&d, &doc)["unread"], "serverRead": server_read }),
    );

    j.step("the title bar's panels toggle folds the doc's rail");
    let (toggle, d) = shell.wait(SETTLE, |d| painted(d, "library-rail-toggle"));
    let shown = detail(&d)["rail"] == json!(true);
    shell.click("library-rail-toggle");
    let (folded, d) = shell.wait(SETTLE, |d| detail(d)["rail"] == json!(false));
    j.guard(
        "with a doc open the bar carries the toggle, and it hides the rail",
        toggle && shown && folded && !painted(&d, "doc-rail"),
        json!({ "toggle": toggle, "rail": detail(&d)["rail"], "painted": painted(&d, "doc-rail") }),
    );
    shell.click("library-rail-toggle");
    let (back, d) = shell.wait(SETTLE, |d| detail(d)["rail"] == json!(true));
    j.guard(
        "a second press brings it back",
        back && painted(&d, "doc-rail"),
        json!({ "rail": detail(&d)["rail"], "painted": painted(&d, "doc-rail") }),
    );

    j.step("with a remote the bar offers View on GitHub, linking the doc's blob");
    let (linked, d) = shell.wait(SETTLE, |d| {
        painted(d, "library-web-url") && detail(d)["webUrl"].is_string()
    });
    let url = detail(&d)["webUrl"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.guard(
        "the open doc's crumb carries View on GitHub at its blob on the branch",
        linked
            && url.starts_with("https://github.invalid/acme/thoughts/blob/")
            && url.ends_with("/plans/detail-doc.md"),
        json!({ "painted": painted(&d, "library-web-url"), "linked": linked }),
    );

    j.step("Edit raw shows the frontmatter block in place of the properties");
    // Folding Contents gives Properties the rail, as a long property list needs.
    shell.click("doc-rail-contents");
    let (fields, _) = shell.wait(SETTLE, |d| {
        painted(d, "fm-raw-edit") && !painted(d, "doc-contents:0")
    });
    shell.click("fm-raw-edit");
    let (raw, d) = shell.wait(SETTLE, |d| detail(d)["frontmatter"] == json!("raw"));
    j.guard(
        "the raw editor holds the file's block, and the property rows step aside",
        fields
            && raw
            && painted(&d, "fm-raw")
            && !painted(&d, "fm-title")
            && detail(&d)["raw"].as_str().map(str::to_string) == block(DETAIL),
        json!({ "frontmatter": detail(&d)["frontmatter"], "raw": detail(&d)["raw"] }),
    );
    shell.click("fm-raw-cancel");
    let (back, d) = shell.wait(SETTLE, |d| {
        detail(d)["frontmatter"] == json!("fields") && painted(d, "fm-title")
    });
    j.guard(
        "Cancel raw edit brings the property rows back, clean",
        back && clean(&d),
        json!({ "dirty": detail(&d)["dirty"] }),
    );

    j.step("property edits save to the file's frontmatter and leave the body alone");
    shell.fill("fm-title", "Detail doc renamed");
    shell.click("fm-status");
    shell.wait(SETTLE, |d| painted(d, "fm-status:active"));
    shell.click("fm-status:active");
    let (drafted, d) = shell.wait(SETTLE, |d| {
        field(d, "status") == &json!("active") && field(d, "title") == &json!("Detail doc renamed")
    });
    j.guard(
        "the draft shows unsaved, with the saved status beside the new one",
        drafted
            && detail(&d)["status"] == json!("Unsaved")
            && painted(&d, "fm-status-was")
            && detail(&d)["edited"] == json!(["title", "status"]),
        json!({ "status": detail(&d)["status"], "edited": detail(&d)["edited"] }),
    );
    let before = read(&path);
    shell.click("doc-rail-save");
    let (saved, d) = shell.wait(SETTLE, |d| clean(d) && detail(d)["edited"] == json!([]));
    let after = read(&path);
    let fresh = io.handle().block_on(client.get_doc(doc.clone())).ok();
    let fm = fresh.as_ref().map(|f| f.meta.fm.clone());
    j.guard(
        "Save writes title and status to disk, the body byte for byte as it was",
        saved
            && after.contains("title: Detail doc renamed")
            && after.contains("status: active")
            && body(&after) == body(&before),
        json!({ "status": detail(&d)["status"], "error": detail(&d)["error"] }),
    );
    j.guard(
        "the server reads the new title and status back",
        fm.as_ref().and_then(|f| f.title.as_deref()) == Some("Detail doc renamed")
            && fm.as_ref().and_then(|f| f.status.as_deref()) == Some("active"),
        json!({ "title": fm.as_ref().map(|f| &f.title), "status": fm.as_ref().map(|f| &f.status) }),
    );

    j.step("a save whose read-back fails still hands Edit raw the block it wrote");
    let armed = shell.ask(json!({ "op": "fail", "savedReads": 1 }));
    shell.fill("fm-project", "unread");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    shell.click("doc-rail-save");
    let (saved, _) = shell.wait(SETTLE, |d| {
        clean(d) && detail(d)["edited"] == json!([]) && detail(d)["stale"] != json!(true)
    });
    let written = read(&path);
    shell.click("fm-raw-edit");
    let (raw, d) = shell.wait(SETTLE, |d| detail(d)["frontmatter"] == json!("raw"));
    j.guard(
        "the raw editor holds the saved block, not the one read before the save",
        armed["ok"] == json!(true)
            && saved
            && raw
            && written.contains("project: unread")
            && detail(&d)["raw"].as_str().map(str::to_string) == block(&written),
        json!({ "raw": detail(&d)["raw"], "armed": armed }),
    );
    shell.click("fm-raw-cancel");
    shell.wait(SETTLE, |d| {
        detail(d)["frontmatter"] == json!("fields") && painted(d, "fm-title")
    });

    j.step("the related field resolves its links, and the picker links another thought");
    let (resolved, d) = shell.wait(SETTLE, |d| {
        related(d, "linked-doc")["kind"] == json!("doc")
            && related(d, "missing-doc")["kind"] == json!("unresolved")
    });
    j.guard(
        "a stem links its doc, a URL stays external, and a miss reads unresolved",
        resolved
            && related(&d, "linked-doc")["title"] == json!("Linked doc")
            && related(&d, "https://example.com/spec")["kind"] == json!("external"),
        json!({ "related": detail(&d)["related"] }),
    );
    shell.click("fm-related-link");
    let (opened, d) = shell.wait(SETTLE, |d| picker_ids(d).contains(&target));
    j.guard(
        "Link a thought opens the picker without the doc itself or what it links",
        opened && !picker_ids(&d).contains(&doc) && !picker_ids(&d).contains(&linked_id),
        json!({ "picker": painted(&d, "fm-related-picker") }),
    );
    shell.type_text("Picker");
    let (narrowed, _) = shell.wait(SETTLE, |d| picker_ids(d) == vec![target.clone()]);
    shell.click(&format!("fm-related-pick:{target}"));
    let (picked, d) = shell.wait(SETTLE, |d| {
        related(d, "picker-target")["kind"] == json!("doc") && detail(d)["picker"].is_null()
    });
    j.guard(
        "picking writes the stem that resolves back to it, shown as its title",
        narrowed
            && picked
            && related(&d, "picker-target")["title"] == json!("Picker target")
            && detail(&d)["edited"] == json!(["related"]),
        json!({ "related": detail(&d)["related"], "edited": detail(&d)["edited"] }),
    );
    shell.click("doc-rail-save");
    let (saved, _) = shell.wait(SETTLE, |d| clean(d) && detail(d)["edited"] == json!([]));
    let fresh = io.handle().block_on(client.get_doc(doc.clone())).ok();
    let links = fresh.map(|f| f.meta.fm.related).unwrap_or_default();
    j.guard(
        "the link saves to disk and the server reads it back",
        saved
            && read(&path).contains("picker-target")
            && links
                == [
                    "linked-doc",
                    "https://example.com/spec",
                    "missing-doc",
                    "picker-target",
                ],
        json!({ "related": links }),
    );

    j.step("a linked doc opens from the related list, named in the crumb from the loaded doc");
    shell.click("library-box:plan");
    shell.wait(SETTLE, |d| {
        library(d)["box"] == json!("plan")
            && row(d, &linked_id).is_null()
            && !row(d, &doc).is_null()
    });
    shell.click("fm-related-open:linked-doc");
    let (opened, d) = shell.wait(SETTLE, |d| showing(d, &linked_id));
    j.guard(
        "the link opens the note though Plans doesn't list it, and the crumb ends in its title",
        opened
            && row(&d, &linked_id).is_null()
            && library(&d)["breadcrumb"]["segments"] == json!(["Library", "Plans", "Linked doc"]),
        json!({ "breadcrumb": library(&d)["breadcrumb"] }),
    );
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));
    shell.click("library-box:all");
    shell.wait(SETTLE, |d| painted(d, &format!("library-row:{linked_id}")));

    j.step("a click on the preview edits the body in the shared editor");
    shell.click("doc-preview");
    let (editing, _) = shell.wait(SETTLE, |d| {
        detail(d)["mode"] == json!("edit") && painted(d, "doc-editor")
    });
    shell.click("doc-editor");
    shell.key(end_chord());
    shell.type_text("EDITED_BODY");
    let (typed, d) = shell.wait(SETTLE, |d| detail(d)["status"] == json!("Unsaved"));
    j.guard(
        "the editor opens on the body, and typing reads unsaved",
        editing
            && typed
            && detail(&d)["text"]
                .as_str()
                .is_some_and(|t| t.ends_with("EDITED_BODY") && !t.starts_with("---")),
        json!({ "mode": detail(&d)["mode"], "status": detail(&d)["status"] }),
    );
    let before = read(&path);
    let handled = shell.key(save_chord());
    let (saved, _) = shell.wait(SETTLE, clean);
    let after = read(&path);
    j.guard(
        "the save chord writes the body, the frontmatter's bytes untouched",
        handled
            && saved
            && body(&after).ends_with("EDITED_BODY")
            && block(&after) == block(&before),
        json!({ "handled": handled }),
    );
    shell.key("escape");
    let (reading, d) = shell.wait(SETTLE, |d| detail(d)["mode"] == json!("read"));
    j.guard(
        "Escape returns to the rendered doc",
        reading && painted(&d, "doc-preview"),
        json!({ "mode": detail(&d)["mode"] }),
    );

    j.step("an outside write under a property draft surfaces as a conflict, and Reload adopts it");
    shell.click("fm-status");
    shell.wait(SETTLE, |d| painted(d, "fm-status:implemented"));
    shell.click("fm-status:implemented");
    shell.wait(SETTLE, |d| field(d, "status") == &json!("implemented"));
    distinct_mtime();
    let outside = read(&path).replace("Closing words.", "Outside words.");
    std::fs::write(&path, &outside).expect("write from outside");
    shell.click("doc-rail-save");
    let (conflict, d) = shell.wait(SETTLE, |d| {
        detail(d)["error"]["code"] == json!("doc_conflict") && painted(d, "doc-reload")
    });
    j.guard(
        "the save is refused as doc_conflict, the draft kept and the file untouched",
        conflict
            && detail(&d)["conflict"] == json!(true)
            && field(&d, "status") == &json!("implemented")
            && read(&path) == outside,
        json!({ "error": detail(&d)["error"], "status": field(&d, "status") }),
    );
    shell.click("doc-reload");
    let (reloaded, d) = shell.wait(SETTLE, |d| {
        clean(d)
            && detail(d)["error"].is_null()
            && detail(d)["text"]
                .as_str()
                .is_some_and(|t| t.contains("Outside words."))
    });
    j.guard(
        "Reload from disk drops the draft and shows the outside edit",
        reloaded && field(&d, "status") == &json!("active"),
        json!({ "status": field(&d, "status"), "edited": detail(&d)["edited"] }),
    );

    j.step("switching docs with unsaved changes asks first");
    let linked_row = format!("library-row:{linked_id}");
    shell.fill("fm-project", "elsewhere");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    shell.click(&linked_row);
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    j.guard(
        "the Unsaved changes prompt holds the doc open",
        asked && showing(&d, &doc),
        json!({ "selected": library(&d)["selected"] }),
    );
    shell.key("escape");
    let (stayed, d) = shell.wait(SETTLE, |d| !painted(d, "doc-unsaved"));
    j.guard(
        "Escape closes the prompt and keeps the edit, still unsaved",
        stayed && showing(&d, &doc) && detail(&d)["dirty"] == json!(true),
        json!({ "selected": library(&d)["selected"], "dirty": detail(&d)["dirty"] }),
    );
    shell.click(&linked_row);
    shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    shell.click("doc-unsaved-save");
    let (saved, d) = shell.wait(SETTLE, |d| showing(d, &linked_id));
    j.guard(
        "Save writes the edit, then opens the other doc",
        saved && !painted(&d, "doc-unsaved") && read(&path).contains("project: elsewhere"),
        json!({ "selected": library(&d)["selected"] }),
    );
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));
    shell.fill("fm-project", "discarded");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    shell.click(&linked_row);
    shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    shell.click("doc-unsaved-discard");
    let (switched, d) = shell.wait(SETTLE, |d| showing(d, &linked_id));
    j.guard(
        "Discard drops the edit and opens the other doc",
        switched && !painted(&d, "doc-unsaved") && !read(&path).contains("discarded"),
        json!({ "selected": library(&d)["selected"] }),
    );
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));

    j.step("a save the prompt starts that fails shows why and lets you choose again");
    shell.fill("fm-project", "refused");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    distinct_mtime();
    let outside = read(&path).replace("Outside words.", "Refused words.");
    std::fs::write(&path, &outside).expect("write from outside");
    shell.click(&linked_row);
    shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    shell.click("doc-unsaved-save");
    let (failed, d) = shell.wait(SETTLE, |d| {
        painted(d, "doc-unsaved-error") && detail(d)["saving"] == json!(false)
    });
    j.guard(
        "the prompt stays up with the conflict, asking again rather than saving",
        failed
            && painted(&d, "doc-unsaved")
            && library(&d)["prompt"]["state"] == json!("asking")
            && showing(&d, &doc)
            && detail(&d)["error"]["code"] == json!("doc_conflict"),
        json!({ "prompt": library(&d)["prompt"], "error": detail(&d)["error"] }),
    );
    shell.click("doc-unsaved-discard");
    let (switched, d) = shell.wait(SETTLE, |d| showing(d, &linked_id));
    j.guard(
        "Discard still answers it, and the file keeps the outside write",
        switched && !painted(&d, "doc-unsaved") && read(&path) == outside,
        json!({ "selected": library(&d)["selected"] }),
    );
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));

    j.step("an edit made while the next doc reads asks before the doc is dropped");
    let raced = shell.click_then_type(&linked_row, "fm-project", "racing");
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    j.guard(
        "the next doc's landing asks, and the edited doc stays open",
        raced && asked && showing(&d, &doc) && detail(&d)["dirty"] == json!(true),
        json!({ "asked": asked, "shown": detail(&d)["id"], "dirty": detail(&d)["dirty"] }),
    );
    shell.key("escape");
    let (stayed, d) = shell.wait(SETTLE, |d| !painted(d, "doc-unsaved"));
    j.guard(
        "Cancel keeps the edited doc selected, still unsaved",
        stayed
            && showing(&d, &doc)
            && library(&d)["selected"] == json!(doc)
            && detail(&d)["dirty"] == json!(true),
        json!({ "selected": library(&d)["selected"], "dirty": detail(&d)["dirty"] }),
    );

    j.step("changing the project with unsaved changes asks first");
    let scope = library(&d)["scope"].as_str().map(str::to_string);
    let pick = |shell: &mut Shell, to: Option<&str>| {
        shell.click("library-all-projects");
        shell.wait(SETTLE, |d| painted(d, "library-picker"));
        shell.click(&format!("library-picker:{}", to.unwrap_or("all")));
    };
    // Any other scope: "all" from a project, or the project from "all".
    let other = scope.is_none().then_some("demo");
    pick(&mut shell, other);
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    j.guard(
        "the prompt holds the project and the doc",
        asked && library(&d)["scope"] == json!(scope) && showing(&d, &doc),
        json!({ "asked": asked, "scope": library(&d)["scope"] }),
    );
    shell.key("escape");
    let (stayed, d) = shell.wait(SETTLE, |d| !painted(d, "doc-unsaved"));
    j.guard(
        "Cancel keeps the project and the unsaved edit",
        stayed && library(&d)["scope"] == json!(scope) && detail(&d)["dirty"] == json!(true),
        json!({ "scope": library(&d)["scope"], "dirty": detail(&d)["dirty"] }),
    );
    pick(&mut shell, other);
    shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    shell.click("doc-unsaved-discard");
    let (moved, d) = shell.wait(SETTLE, |d| {
        !painted(d, "doc-unsaved") && library(d)["scope"] != json!(scope)
    });
    j.guard(
        "Discard changes the project, closes the doc and leaves the file alone",
        moved && library(&d)["selected"].is_null() && !read(&path).contains("racing"),
        json!({ "scope": library(&d)["scope"], "selected": library(&d)["selected"] }),
    );
    pick(&mut shell, scope.as_deref());
    shell.wait(SETTLE, |d| library(d)["scope"] == json!(scope));
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));

    j.step("leaving the Library with unsaved changes asks first");
    // demo remembers the linked doc; "all" holds the edited one.
    pick(&mut shell, Some("demo"));
    shell.wait(SETTLE, |d| library(d)["scope"] == json!("demo"));
    shell.click(&linked_row);
    shell.wait(SETTLE, |d| showing(d, &linked_id));
    pick(&mut shell, None);
    shell.wait(SETTLE, |d| library(d)["scope"].is_null());
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));
    shell.fill("fm-project", "leaving");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    shell.click(&format!("projects:{project}"));
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    j.guard(
        "the prompt holds the Library and the edited doc",
        asked
            && page(&d) == "library"
            && showing(&d, &doc)
            && detail(&d)["dirty"] == json!(true)
            && library(&d)["prompt"]["target"]["leave"]["page"] == json!("board"),
        json!({ "page": page(&d), "prompt": library(&d)["prompt"] }),
    );
    shell.key("escape");
    let (stayed, d) = shell.wait(SETTLE, |d| !painted(d, "doc-unsaved"));
    j.guard(
        "Cancel stays in the Library with the edit",
        stayed && page(&d) == "library" && detail(&d)["dirty"] == json!(true),
        json!({ "page": page(&d), "dirty": detail(&d)["dirty"] }),
    );
    shell.click(&format!("projects:{project}"));
    shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    shell.click("doc-unsaved-save");
    let (left, d) = shell.wait(SETTLE, |d| page(d) == "board");
    j.guard(
        "Save writes the edit, then leaves",
        left && !painted(&d, "doc-unsaved") && read(&path).contains("project: leaving"),
        json!({ "page": page(&d) }),
    );
    shell.chord("nav.projectDocs");
    let (arrived, d) = shell.wait(SETTLE, |d| page(d) == "library" && showing(d, &linked_id));
    j.guard(
        "the project's remembered doc opens without asking",
        arrived && !painted(&d, "doc-unsaved"),
        json!({ "selected": library(&d)["selected"] }),
    );

    j.step("going back from the Library asks too, and Discard leaves the file as saved");
    pick(&mut shell, None);
    shell.wait(SETTLE, |d| library(d)["scope"].is_null());
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));
    shell.fill("fm-project", "dropped");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    shell.chord("nav.back");
    let (asked, d) = shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    j.guard(
        "Go Back holds for the prompt",
        asked && page(&d) == "library" && library(&d)["prompt"]["target"]["leave"] == json!("back"),
        json!({ "page": page(&d), "prompt": library(&d)["prompt"] }),
    );
    shell.click("doc-unsaved-discard");
    let (back, d) = shell.wait(SETTLE, |d| page(d) == "board" && !painted(d, "doc-unsaved"));
    let on_disk = read(&path);
    j.guard(
        "Discard goes back, and the file keeps the saved edit",
        back && !painted(&d, "doc-unsaved")
            && on_disk.contains("project: leaving")
            && !on_disk.contains("dropped"),
        json!({ "page": page(&d) }),
    );
    shell.click("rail-library");
    let (returned, d) = shell.wait(SETTLE, |d| page(d) == "library" && showing(d, &doc));
    j.guard(
        "back in the Library the doc reads from disk, clean",
        returned && clean(&d) && field(&d, "project") == &json!("leaving"),
        json!({ "dirty": detail(&d)["dirty"], "project": field(&d, "project") }),
    );
    pick(&mut shell, scope.as_deref());
    shell.wait(SETTLE, |d| library(d)["scope"] == json!(scope));
    shell.click(&doc_row);
    shell.wait(SETTLE, |d| showing(d, &doc));

    j.step("the open doc is remembered with the last search");
    shell = shell.relaunch(&io, &sandbox);
    shell.wait(SETTLE, |d| painted(d, "rail-library"));
    shell.click("rail-library");
    let (remembered, d) = shell.wait(SETTLE, |d| showing(d, &doc));
    j.guard(
        "a relaunch opens the Library on the doc that was open",
        remembered && library(&d)["selected"] == json!(doc),
        json!({ "selected": library(&d)["selected"] }),
    );

    j.step("renaming an open doc updates its path, including a case-only rename");
    let parent = path.parent().expect("doc parent dir");
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .expect("doc file name");
    let cased_name = stem.to_ascii_uppercase().replace(".MD", ".md");
    let cased_path = parent.join(&cased_name);
    std::fs::rename(&path, &cased_path).expect("case-only rename");
    let cased_id = cased_path.to_string_lossy().into_owned();
    j.alias(&cased_id, "$CASED_DOC");
    let (cased, d_cased) = shell.wait(SETTLE, |d| {
        showing(d, &cased_id)
            && detail(d)["relPath"]
                .as_str()
                .is_some_and(|rel| rel.ends_with(&cased_name))
    });
    let moved_name = "renamed-while-open.md";
    let moved_path = parent.join(moved_name);
    std::fs::rename(&cased_path, &moved_path).expect("full rename");
    let moved_id = moved_path.to_string_lossy().into_owned();
    j.alias(&moved_id, "$MOVED_DOC");
    let (moved, d_moved) = shell.wait(SETTLE, |d| {
        showing(d, &moved_id)
            && detail(d)["relPath"]
                .as_str()
                .is_some_and(|rel| rel.ends_with(moved_name))
            && related(d, "linked-doc")["kind"] == json!("doc")
    });
    j.guard(
        "both the case-only rename and the full rename update the open doc's id, relative path, and related links",
        cased
            && moved
            && library(&d_moved)["selected"] == json!(moved_id)
            && related(&d_moved, "linked-doc")["kind"] == json!("doc"),
        json!({
            "casedId": detail(&d_cased)["id"],
            "casedRel": detail(&d_cased)["relPath"],
            "movedId": detail(&d_moved)["id"],
            "movedRel": detail(&d_moved)["relPath"],
            "relatedResolved": related(&d_moved, "linked-doc")["kind"],
        }),
    );

    j.step(
        "deleting a doc never follows an older identical copy, and writes never follow a rename",
    );
    let copy_text = self::linked("Identical copy");
    let older_copy = shared.join("notes/older-identical-copy.md");
    let older_copy_id = older_copy.to_string_lossy().into_owned();
    j.alias(&older_copy_id, "$OLDER_COPY");
    std::fs::write(&older_copy, &copy_text).expect("write older copy");
    let (older_indexed, _) = shell.wait(SETTLE, |d| !row(d, &older_copy_id).is_null());
    let ephemeral = shared.join("notes/ephemeral-copy.md");
    let ephemeral_id = ephemeral.to_string_lossy().into_owned();
    j.alias(&ephemeral_id, "$EPHEMERAL");
    std::fs::write(&ephemeral, &copy_text).expect("write ephemeral copy");
    let ephemeral_row = format!("library-row:{ephemeral_id}");
    shell.wait(SETTLE, |d| painted(d, &ephemeral_row));
    shell.click(&ephemeral_row);
    shell.wait(SETTLE, |d| showing(d, &ephemeral_id));
    std::fs::remove_file(&ephemeral).expect("delete ephemeral copy");
    let (dropped, _) = shell.wait(SETTLE, |d| row(d, &ephemeral_id).is_null());
    shell.fill("fm-project", "overwritten");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    shell.click("doc-rail-save");
    let (settled, d_deleted) = shell.wait(SETTLE, |d| {
        detail(d)["saving"] == json!(false)
            && (detail(d)["error"]["code"].is_string() || detail(d)["dirty"] == json!(false))
    });
    let older_after = read(&older_copy);
    j.guard(
        "deleting a doc with an older identical copy refuses to save and leaves the older copy untouched",
        older_indexed
            && dropped
            && settled
            && detail(&d_deleted)["id"] == json!(ephemeral_id)
            && detail(&d_deleted)["error"]["code"] == json!("doc_not_found")
            && older_after == copy_text,
        json!({
            "id": detail(&d_deleted)["id"],
            "error": detail(&d_deleted)["error"]["code"],
            "olderUnchanged": older_after == copy_text,
        }),
    );

    let fresh_text = self::linked("Dirty rename");
    let fresh = shared.join("notes/dirty-rename.md");
    let fresh_id = fresh.to_string_lossy().into_owned();
    j.alias(&fresh_id, "$FRESH");
    std::fs::write(&fresh, &fresh_text).expect("write fresh doc");
    let fresh_row = format!("library-row:{fresh_id}");
    shell.wait(SETTLE, |d| painted(d, &fresh_row));
    shell.click(&fresh_row);
    let (prompted, _) = shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    if prompted {
        shell.click("doc-unsaved-discard");
    }
    shell.wait(SETTLE, |d| showing(d, &fresh_id));
    shell.fill("fm-project", "dirty-write");
    shell.wait(SETTLE, |d| detail(d)["dirty"] == json!(true));
    let fresh_moved = shared.join("notes/dirty-rename-moved.md");
    let fresh_moved_id = fresh_moved.to_string_lossy().into_owned();
    j.alias(&fresh_moved_id, "$FRESH_MOVED");
    std::fs::rename(&fresh, &fresh_moved).expect("rename dirty doc");
    shell.wait(SETTLE, |d| {
        row(d, &fresh_id).is_null() && !row(d, &fresh_moved_id).is_null()
    });
    shell.click("doc-rail-save");
    let (save_settled, d_write) = shell.wait(SETTLE, |d| {
        detail(d)["saving"] == json!(false)
            && (detail(d)["error"]["code"].is_string() || detail(d)["dirty"] == json!(false))
    });
    let fresh_moved_after = read(&fresh_moved);
    j.guard(
        "saving a dirty tab under its old id after a rename is refused and leaves the renamed file untouched",
        save_settled
            && detail(&d_write)["error"]["code"] == json!("doc_not_found")
            && fresh_moved_after == fresh_text,
        json!({
            "error": detail(&d_write)["error"]["code"],
            "renamedUnchanged": fresh_moved_after == fresh_text,
        }),
    );

    let dup_text = self::linked("Template copy");
    let dup_src = shared.join("notes/template-src.md");
    let dup_src_id = dup_src.to_string_lossy().into_owned();
    j.alias(&dup_src_id, "$DUP_SRC");
    std::fs::write(&dup_src, &dup_text).expect("write template src");
    let dup_src_row = format!("library-row:{dup_src_id}");
    shell.wait(SETTLE, |d| painted(d, &dup_src_row));
    shell.click(&dup_src_row);
    let (prompted, _) = shell.wait(SETTLE, |d| painted(d, "doc-unsaved"));
    if prompted {
        shell.click("doc-unsaved-discard");
    }
    shell.wait(SETTLE, |d| showing(d, &dup_src_id));
    std::fs::remove_file(&dup_src).expect("remove template src");
    let dup_a = shared.join("notes/template-copy-a.md");
    let dup_b = shared.join("notes/template-copy-b.md");
    let dup_a_id = dup_a.to_string_lossy().into_owned();
    let dup_b_id = dup_b.to_string_lossy().into_owned();
    std::fs::write(&dup_a, &dup_text).expect("write dup a");
    std::fs::write(&dup_b, &dup_text).expect("write dup b");
    shell.wait(SETTLE, |d| {
        row(d, &dup_src_id).is_null()
            && !row(d, &dup_a_id).is_null()
            && !row(d, &dup_b_id).is_null()
    });
    let ambiguous_get = io.handle().block_on(client.get_doc(dup_src_id.clone()));
    j.guard(
        "when multiple newly appeared identical copies match a removed doc, none is followed",
        ambiguous_get.is_err(),
        json!({ "followed": ambiguous_get.is_ok() }),
    );

    let big_head = "---\ntitle: Big doc\ntype: note\nstatus: active\n---\n\n";
    let big_fill = "log line that every export shares\n".repeat(2100);
    let big_a = shared.join("notes/big-a.md");
    let big_b = shared.join("notes/big-b.md");
    let big_a_id = big_a.to_string_lossy().into_owned();
    let big_b_id = big_b.to_string_lossy().into_owned();
    std::fs::write(&big_a, format!("{big_head}{big_fill}TAIL 1111\n")).expect("write big a");
    shell.wait(SETTLE, |d| !row(d, &big_a_id).is_null());
    std::fs::remove_file(&big_a).expect("remove big a");
    shell.wait(SETTLE, |d| row(d, &big_a_id).is_null());
    std::fs::write(&big_b, format!("{big_head}{big_fill}TAIL 2222\n")).expect("write big b");
    shell.wait(SETTLE, |d| !row(d, &big_b_id).is_null());
    let big_follow = io.handle().block_on(client.get_doc(big_a_id));

    let empty_a = shared.join("notes/empty-one.md");
    let empty_b = shared.join("notes/empty-two.md");
    let empty_a_id = empty_a.to_string_lossy().into_owned();
    let empty_b_id = empty_b.to_string_lossy().into_owned();
    std::fs::write(&empty_a, "").expect("write empty a");
    shell.wait(SETTLE, |d| !row(d, &empty_a_id).is_null());
    std::fs::remove_file(&empty_a).expect("remove empty a");
    shell.wait(SETTLE, |d| row(d, &empty_a_id).is_null());
    std::fs::write(&empty_b, "").expect("write empty b");
    shell.wait(SETTLE, |d| !row(d, &empty_b_id).is_null());
    let empty_follow = io.handle().block_on(client.get_doc(empty_a_id));
    j.guard(
        "a doc differing past 64 KiB and an empty file are never followed as renames",
        big_follow.is_err() && empty_follow.is_err(),
        json!({ "bigFollowed": big_follow.is_ok(), "emptyFollowed": empty_follow.is_ok() }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
