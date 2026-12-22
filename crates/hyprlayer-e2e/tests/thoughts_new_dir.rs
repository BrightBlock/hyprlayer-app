//! A doc written into a directory created in the same instant, as a shell's
//! `mkdir handoffs && cat > handoffs/x.md` does, reaches the index. On Linux the
//! watch on the new directory lands after the file.
#![cfg(unix)] // windows: writes its doc with a POSIX `mkdir && cat` line through `/bin/sh`, which the Windows shell can't run

use std::path::Path;
use std::time::Duration;

use hyprlayer_core::index::indexer::ThoughtQuery;
use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};
use hyprlayer_server::client::RpcClient;

const IO: Duration = Duration::from_secs(10);
const DOC: &str = "---\ntitle: Same instant\ntype: handoff\ndate: 2026-01-01\n---\n\nBody.\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thoughts_new_dir() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("thoughts_new_dir", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;

    j.step("a note marks out the project's shared thoughts");
    let note = j
        .call(
            &client,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.clone()),
                    scope: "shared".into(),
                    doc_type: "note".into(),
                    title: "Anchor".into(),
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
                id: text(&note, "/id"),
            },
        )
        .await
        .expect("resolve_doc_path");
    let shared = Path::new(&text(&resolved, ""))
        .parent()
        .and_then(Path::parent)
        .expect("notes sits in the shared dir")
        .to_path_buf();
    let anchored = indexed(&client, &text(&note, "/id")).await;
    j.guard("the note is indexed", anchored, json!({}));
    // The config poll's reload of onboarding's write rescans the index; let it pass first.
    tokio::time::sleep(Duration::from_secs(3)).await;

    j.step("one shell command makes handoffs/ and writes a doc into it");
    let doc = shared.join("handoffs").join("2026-01-01-same-instant.md");
    // printf, not a pipe into cat: a later write would reach the new watch as a modify.
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"mkdir "$1" && printf '%s' "$3" > "$2""#)
        .arg("sh")
        .arg(shared.join("handoffs"))
        .arg(&doc)
        .arg(DOC)
        .status()
        .expect("run the shell");
    let found = indexed(&client, &doc.to_string_lossy()).await;
    j.guard(
        "the doc is indexed",
        status.success() && found,
        json!({ "wrote": status.success(), "indexed": found }),
    );
    j.finish();
}

/// Polls `query_docs` outside the transcript until `id` is listed.
async fn indexed(client: &RpcClient, id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + IO;
    loop {
        let listed = client
            .query_docs(ThoughtQuery::default())
            .await
            .is_ok_and(|r| r.items.iter().any(|item| item.id == id));
        if listed || tokio::time::Instant::now() >= deadline {
            return listed;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
