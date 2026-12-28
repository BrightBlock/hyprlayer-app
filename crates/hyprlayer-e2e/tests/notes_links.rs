use std::path::{Path, PathBuf};

use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::symlinks::remove_symlink;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};

const NOTE: &str = "kept only here\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notes_links() {
    let sandbox = Sandbox::new();
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("notes_links", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &client, &project, "Linked").await;
    let id = text(&view, "/item/id");
    let links = PathBuf::from(text(&view, "/item/worktreePath")).join("thoughts");
    let is_link = |name: &str| {
        links
            .join(name)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_symlink())
    };
    j.step("repair links when a folder of the person's own files is where one belongs");
    let mine = links.join("shared/mine.md");
    remove_symlink(links.join("shared")).expect("take the link out");
    std::fs::create_dir(links.join("shared")).expect("make a folder");
    std::fs::write(&mine, NOTE).expect("write a note");
    let repair = || Request::ReprovisionWorkstream { id: id.clone() };
    let refused = j.call(&client, repair()).await.err();
    let kept = is_note(&mine);
    j.guard(
        "the repair is refused and the files stay",
        refused.is_some() && kept,
        json!({
            "code": refused.as_ref().map(|e| e.code.clone()),
            "remedy": refused.and_then(|e| e.remedy),
            "file_kept": kept,
        }),
    );

    j.step("repair again once the files are moved out");
    std::fs::rename(&mine, sandbox.home.join("mine.md")).expect("move the note out");
    let repaired = j.call(&client, repair()).await.is_ok();
    let linked = ["e2e", "shared", "global"].map(is_link);
    j.guard(
        "the empty folder is replaced by the link",
        repaired && linked == [true; 3],
        json!({ "repaired": repaired, "links": linked }),
    );
    j.finish();
}

fn is_note(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text == NOTE)
}
