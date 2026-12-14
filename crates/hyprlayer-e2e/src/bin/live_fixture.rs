//! G10's live-check fixture: a sandboxed server with `HYPRLAYER_LIVE_REPO` (a clone of
//! the private `hyprlayer-live-tests` repo, ADR-0012) imported, a workstream with a plan attached and two
//! edited files, and on unix a stub implement session to take a review. Prints one JSON line,
//! then serves until `<sandbox>/stop` exists.

use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let source = PathBuf::from(
        std::env::var_os("HYPRLAYER_LIVE_REPO").expect("HYPRLAYER_LIVE_REPO names a local clone"),
    );
    let sandbox = Sandbox::new();
    #[cfg(unix)] // windows: the implement agent stub is a `#!/bin/sh` script
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::SESSION_LIFECYCLE);
    let repo = sandbox.home.join("code").join("hyprlayer-live-tests");
    std::fs::create_dir_all(repo.parent().expect("code dir")).expect("create the code dir");
    sandbox.git(
        &sandbox.home,
        &[
            "clone",
            "--quiet",
            "--no-hardlinks",
            &source.display().to_string(),
            &repo.display().to_string(),
        ],
    );
    let mut j = Journey::new("live_fixture", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "G10 live review").await;
    let ws = text(&view, "/item/id");
    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
    let created = j
        .call(
            &client,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.clone()),
                    scope: "project".into(),
                    doc_type: "plan".into(),
                    title: "G10 live plan".into(),
                    date: "2026-11-29".into(),
                    ticket: None,
                    tags: vec![],
                },
            },
        )
        .await
        .expect("create_doc");
    let doc = text(&created, "/id");
    let doc_path = text(
        &j.call(&client, Request::ResolveDocPath { id: doc.clone() })
            .await
            .expect("resolve_doc_path"),
        "",
    );
    j.call(
        &client,
        Request::AttachWorkstreamDoc {
            id: ws.clone(),
            doc_path: doc_path.clone(),
            role: "plan".into(),
        },
    )
    .await
    .expect("attach_workstream_doc");
    let calc = "pub fn total(items: &[u32]) -> u32 {\n    let mut sum = 0;\n    for item in items {\n        sum += item;\n    }\n    sum\n}\n";
    std::fs::create_dir_all(worktree.join("src")).expect("create src");
    std::fs::write(worktree.join("src/calc.rs"), calc).expect("write calc.rs");
    let readme = worktree.join("README.md");
    let edited = format!(
        "{}\nReviewed live from the GPUI client.\n",
        std::fs::read_to_string(&readme).unwrap_or_default()
    );
    std::fs::write(&readme, edited).expect("edit the README");
    #[cfg(unix)]
    let implement = Some(launch_implement(&client, &ws).await);
    #[cfg(not(unix))]
    let implement: Option<String> = None;
    println!(
        "{}",
        json!({
            "sandbox": sandbox.root,
            "appData": sandbox.app_data,
            "appConfig": sandbox.app_config,
            "socket": server.socket(),
            "serverPid": server.pid(),
            "project": project,
            "workstreamId": ws,
            "worktree": worktree,
            "docId": doc,
            "docPath": doc_path,
            "implement": implement,
        })
    );
    let stop = sandbox.root.join("stop");
    while !stop.exists() {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    drop(j);
}

#[cfg(unix)]
async fn launch_implement(client: &hyprlayer_server::client::RpcClient, ws: &str) -> String {
    use hyprlayer_core::{Harness, SessionEvent, Stage};
    use hyprlayer_server::streams::StreamStartOpts;
    let (session, _, _, mut events) = client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::Implement,
            "E2E_IMPLEMENT".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    client
        .launch_and_converse(session.id.clone())
        .await
        .expect("launch_and_converse");
    let _ = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return;
            }
        }
    })
    .await;
    session.id
}
