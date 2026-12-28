use std::path::{Path, PathBuf};

use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_core::runtime::projects::ThoughtsSource;
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, native, text};
use hyprlayer_proto::WireError;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notes_folder_missing() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("notes_folder_missing", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;

    let notes = sandbox.home.join("thoughts");
    let repos = notes.join("repos");
    let demo = repos.join("demo");
    let away = sandbox.home.join("away");
    let write_doc = |title: &str| Request::CreateDoc {
        input: CreateDocumentRequest {
            project_repo_path: Some(project.clone()),
            scope: "shared".into(),
            doc_type: "note".into(),
            title: title.into(),
            date: "2026-01-01".into(),
            ticket: None,
            tags: vec![],
        },
    };
    let to_record = || sandbox.git(&notes, &["status", "--porcelain", "-uall"]);
    let refusal = |refused: Option<WireError>, folder: &Path| {
        json!({
            "code": refused.as_ref().map(|e| e.code.clone()),
            "names_folder": refused.as_ref().is_some_and(|e| {
                e.message.contains(&format!("{} ", native("thoughts").join(folder).display()))
            }),
            "remedy": refused.and_then(|e| e.remedy),
        })
    };

    j.call(&client, write_doc("Synced"))
        .await
        .expect("create_doc");
    let earlier = create_workstream(&mut j, &client, &project, "Earlier").await;
    let earlier = text(&earlier, "/item/id");
    j.call(
        &client,
        Request::ArchiveWorkstream {
            id: earlier.clone(),
            skip_scripts: true,
        },
    )
    .await
    .expect("archive_workstream");
    sandbox.git(&notes, &["add", "-A"]);
    sandbox.git(&notes, &["commit", "-qm", "sync"]);

    j.step("the project's notes folder is moved away, then workstreams are created and restored");
    std::fs::rename(&demo, &away).expect("move the project's notes away");
    let missing = to_record();
    let created = create_workstream(&mut j, &client, &project, "While away").await;
    let left_alone = still_missing(&demo) && to_record() == missing;
    j.guard(
        "the new workstream is made without its links, and the folder stays missing",
        left_alone && text(&created, "/git/thoughts") == "broken",
        json!({ "links": created["git"]["thoughts"], "left_alone": left_alone }),
    );
    let restored = j
        .call(
            &client,
            Request::RestoreWorkstream {
                id: earlier,
                target: None,
            },
        )
        .await
        .expect("restore_workstream");
    let left_alone = still_missing(&demo) && to_record() == missing;
    j.guard(
        "the restored workstream is back without its links, and the folder stays missing",
        left_alone && text(&restored, "/git/thoughts") == "broken",
        json!({ "links": restored["git"]["thoughts"], "left_alone": left_alone }),
    );

    j.step("repair the links and write a document while the folder is away");
    let id = text(&created, "/item/id");
    let repair = || Request::ReprovisionWorkstream { id: id.clone() };
    let refused = j.call(&client, repair()).await.err();
    let left_alone = still_missing(&demo) && to_record() == missing;
    j.guard(
        "the repair says which notes are missing and makes nothing",
        refused.is_some() && left_alone,
        json!({ "refused": refusal(refused, &native("repos/demo")), "left_alone": left_alone }),
    );
    let refused = j.call(&client, write_doc("While away")).await.err();
    let left_alone = still_missing(&demo) && to_record() == missing;
    j.guard(
        "the document is refused and makes nothing",
        refused.is_some() && left_alone,
        json!({ "refused": refusal(refused, &native("repos/demo")), "left_alone": left_alone }),
    );

    let same = Request::InitThoughtsRepo {
        user: "e2e".into(),
        source: ThoughtsSource::Disk {
            path: notes.display().to_string(),
        },
    };
    j.call(&client, same).await.expect("init_thoughts_repo");
    let left_alone = still_missing(&demo) && to_record() == missing;
    j.guard(
        "picking the same notes repo again relinks the workstreams and makes nothing",
        left_alone,
        json!({ "left_alone": left_alone }),
    );

    j.step("set the notes repo up again while every project's folder is gone");
    let all_away = sandbox.home.join("all-away");
    std::fs::rename(&repos, &all_away).expect("move every project's notes away");
    std::fs::create_dir(&repos).expect("leave an empty mount point");
    std::fs::write(repos.join(".DS_Store"), "").expect("write a system file");
    let missing = to_record();
    let again = Request::InitThoughtsRepo {
        user: "e2e".into(),
        source: ThoughtsSource::Create {
            path: notes.display().to_string(),
        },
    };
    let refused = j.call(&client, again).await.err();
    let left_alone = names_in(&repos) == [".DS_Store"] && to_record() == missing;
    j.guard(
        "the setup is refused and the folder stays empty",
        refused.is_some() && left_alone,
        json!({ "refused": refusal(refused, &native("repos")), "left_alone": left_alone }),
    );

    j.step("bring the folders back and repair");
    std::fs::remove_dir_all(&repos).expect("take the mount point out");
    std::fs::rename(&all_away, &repos).expect("bring every project's notes back");
    std::fs::rename(&away, &demo).expect("bring the project's notes back");
    let repaired = j.call(&client, repair()).await.expect("repair");
    let links = PathBuf::from(text(&created, "/item/worktreePath")).join("thoughts");
    let note = names_in(&links.join("shared").join("notes"));
    let clean = to_record().is_empty();
    j.guard(
        "the links lead to the notes, and Git has nothing to record",
        text(&repaired, "/git/thoughts") == "ok" && note.len() == 1 && clean,
        json!({ "links": repaired["git"]["thoughts"], "notes": note, "clean": clean }),
    );
    let wrote = j.call(&client, write_doc("Back")).await.is_ok();
    j.guard("a document is written again", wrote, json!({}));
    j.finish();
}

fn still_missing(folder: &Path) -> bool {
    std::fs::remove_dir_all(folder).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
