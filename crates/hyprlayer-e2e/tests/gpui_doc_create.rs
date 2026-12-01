//! `CreateDocDialog` through the GPUI Library: `doc.new` and the nav's New thought open it, a
//! blank title or a missing project can't create, Create writes the doc and the Library opens
//! it, and a same-day duplicate shows the server's error. Needs `--features gpui`.

use std::time::Duration;

use hyprlayer_core::index::indexer::{SortKey, ThoughtQuery};
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const TITLE: &str = "Created from GPUI";

fn library(dump: &Value) -> &Value {
    &dump["shell"]["library"]
}

fn form(dump: &Value) -> &Value {
    &library(dump)["create"]
}

fn open(dump: &Value) -> bool {
    painted(dump, "create-doc") && form(dump).is_object()
}

async fn find(client: &RpcClient, title: &str) -> Option<String> {
    let deadline = tokio::time::Instant::now() + SETTLE;
    loop {
        let query = ThoughtQuery {
            sort: SortKey::Title,
            limit: Some(100),
            ..ThoughtQuery::default()
        };
        if let Ok(result) = client.query_docs(query).await {
            if let Some(id) = result
                .items
                .iter()
                .find(|d| d.fm.title.as_deref() == Some(title))
                .map(|d| d.id.clone())
            {
                return Some(id);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Opens the dialog's `select` and picks `value`.
fn pick(shell: &mut Shell, select: &str, value: &str) -> bool {
    shell.click(select) && shell.click(&format!("{select}:{value}"))
}

#[test]
fn gpui_doc_create() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_doc_create", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    io.handle().block_on(async {
        j.call(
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
    });
    j.alias(&project, "$PROJECT");

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 1000.0);
    shell.wait(SETTLE, |d| painted(d, "rail-library"));
    shell.click("rail-library");
    shell.wait(SETTLE, |d| painted(d, "library-new"));

    j.step("doc.new opens the create dialog on the Library, with Tauri's defaults");
    let (_, handled) = shell.chord("doc.new");
    let (opened, d) = shell.wait(SETTLE, open);
    j.guard(
        "the chord opens New thought: a note, user scope, the only git project",
        handled
            && opened
            && form(&d)["docType"] == json!("note")
            && form(&d)["scope"] == json!("user")
            && form(&d)["project"] == json!(project)
            && form(&d)["projects"].as_array().map(Vec::len) == Some(1),
        json!({
            "docType": form(&d)["docType"],
            "scope": form(&d)["scope"],
            "project": form(&d)["project"],
        }),
    );
    j.guard(
        "a blank title can't create, and every field paints",
        form(&d)["invalid"] == json!("title")
            && [
                "create-doc-title",
                "create-doc-type",
                "create-doc-scope",
                "create-doc-project",
                "create-doc-ticket",
                "create-doc-tags",
                "create-doc-cancel",
                "create-doc-submit",
            ]
            .iter()
            .all(|id| painted(&d, id)),
        json!({ "invalid": form(&d)["invalid"] }),
    );

    j.step("the global scope drops the project field, and Cancel closes the dialog");
    let picked = pick(&mut shell, "create-doc-scope", "global");
    let d = shell.dump();
    j.guard(
        "global hides Project",
        picked && form(&d)["scope"] == json!("global") && !painted(&d, "create-doc-project"),
        json!({ "scope": form(&d)["scope"] }),
    );
    shell.click("create-doc-cancel");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "create-doc"));
    j.guard("Cancel closes it", closed, json!({}));

    j.step("New thought opens the dialog, and Create writes the doc and opens it");
    shell.click("library-new");
    let (reopened, d) = shell.wait(SETTLE, open);
    j.guard(
        "the nav's New thought opens a fresh form",
        reopened && form(&d)["scope"] == json!("user") && form(&d)["title"] == json!(""),
        json!({ "scope": form(&d)["scope"] }),
    );
    shell.fill("create-doc-title", TITLE);
    pick(&mut shell, "create-doc-type", "plan");
    shell.fill("create-doc-ticket", "ENG-42");
    shell.fill("create-doc-tags", "gpui, e2e");
    let d = shell.dump();
    j.guard(
        "the filled form is valid",
        form(&d)["invalid"].is_null()
            && form(&d)["title"] == json!(TITLE)
            && form(&d)["docType"] == json!("plan"),
        json!({ "invalid": form(&d)["invalid"], "docType": form(&d)["docType"] }),
    );
    shell.click("create-doc-submit");
    let created = io.handle().block_on(find(&client, TITLE));
    let id = created.clone().unwrap_or_default();
    j.alias(&id, "$CREATED");
    let row = format!("library-row:{id}");
    let (shown, d) = shell.wait(SETTLE, |d| {
        !painted(d, "create-doc")
            && library(d)["selected"] == json!(id)
            && library(d)["detail"]["loaded"] == json!(true)
            && painted(d, &row)
    });
    let file = std::fs::read_to_string(&id).unwrap_or_default();
    j.guard(
        "the dialog closes and the Library lists and opens the new doc",
        created.is_some() && shown,
        json!({ "selected": library(&d)["selected"] }),
    );
    j.guard(
        "the file on disk carries the form's title, type, ticket and tags",
        file.contains(&format!("title: {TITLE}"))
            && file.contains("type: plan")
            && file.contains("ENG-42")
            && file.contains("gpui")
            && file.contains("e2e")
            && id.replace('\\', "/").contains("/plans/"),
        json!({ "written": !file.is_empty() }),
    );

    j.step("the same title on the same day is refused with the server's error");
    shell.chord("doc.new");
    shell.wait(SETTLE, open);
    shell.fill("create-doc-title", TITLE);
    pick(&mut shell, "create-doc-type", "plan");
    // The ticket is part of the file name.
    shell.fill("create-doc-ticket", "ENG-42");
    shell.click("create-doc-submit");
    let (refused, d) = shell.wait(SETTLE, |d| form(d)["error"]["code"].is_string());
    j.guard(
        "the dialog stays open with an ErrorNote naming the remedy",
        refused
            && form(&d)["error"]["code"] == json!("doc_exists")
            && painted(&d, "create-doc-error"),
        json!({ "code": form(&d)["error"]["code"] }),
    );
    shell.click("create-doc-error-dismiss");
    let d = shell.dump();
    j.guard(
        "dismissing the note clears it and keeps the form",
        form(&d)["error"].is_null()
            && !painted(&d, "create-doc-error")
            && form(&d)["title"] == json!(TITLE),
        json!({ "error": form(&d)["error"] }),
    );
    shell.key("escape");
    let (gone, _) = shell.wait(SETTLE, |d| !painted(d, "create-doc"));
    j.guard("Escape closes the dialog", gone, json!({}));

    shell.quit();
    drop(server);
    j.finish();
}
