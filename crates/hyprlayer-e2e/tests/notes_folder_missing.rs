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

    let plain = sandbox.fixture_repo("plain", &[("src/main.rs", "fn main() {}\n")]);
    let styles = sandbox.fixture_repo("styles", &[("a.css", ""), ("global/b.css", "")]);
    let cloned = sandbox.home.join("cloned");
    j.step("before any project, setup is pointed at code repos");
    let watched = Watched::new(&sandbox, None);
    for (how, source) in [
        ("opened", disk(&plain)),
        ("picked for a new repo", create(&plain)),
    ] {
        let refused = j.call(&client, source).await.err();
        watched.guard_untouched(&mut j, how, &plain, refused);
    }
    let refused = j.call(&client, clone(&styles, &cloned)).await.err();
    watched.guard_untouched(&mut j, "cloned", &cloned, refused);
    let refused = j.call(&client, clone(&plain, &cloned)).await.err();
    j.guard(
        "cloning there again says the first clone is in the way",
        refused.is_some(),
        json!({ "message": refused.map(|e| e.message) }),
    );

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

    j.call(&client, disk(&notes))
        .await
        .expect("init_thoughts_repo");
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
    let refused = j.call(&client, create(&notes)).await.err();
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

    j.step("with a project linked, setup is pointed at code repos");
    let links = Path::new(&project).join("thoughts");
    let watched = Watched::new(&sandbox, Some(&links));
    let again = sandbox.home.join("cloned-again");
    for (how, source, picked) in [
        ("opened", disk(&plain), &plain),
        ("picked for a new repo", create(&plain), &plain),
        ("cloned", clone(&styles, &again), &again),
    ] {
        let refused = j.call(&client, source).await.err();
        watched.guard_untouched(&mut j, how, picked, refused);
    }
    let refused = j
        .call(
            &client,
            Request::CreateThoughtsProfile {
                name: "code-repo".into(),
                thoughts_repo: Some(plain.display().to_string()),
            },
        )
        .await
        .err();
    watched.guard_untouched(&mut j, "picked for a new profile", &plain, refused);

    j.step("the project's profile already names a code repo");
    let config = sandbox.read(&sandbox.cli_config()).expect("the CLI config");
    let mut named: serde_json::Value = serde_json::from_str(&config).expect("parse the CLI config");
    let thoughts = &mut named["thoughts"];
    thoughts["profiles"]["work"]["backend"] = json!({
        "kind": "git",
        "thoughtsRepo": plain,
        "reposDir": "repos",
        "globalDir": "global",
    });
    for mapping in thoughts["repoMappings"]
        .as_object_mut()
        .expect("the mapped checkouts")
        .values_mut()
    {
        *mapping = json!({ "repo": "demo", "profile": "work" });
    }
    std::fs::write(sandbox.cli_config(), named.to_string()).expect("name the code repo");
    let watched = Watched::new(&sandbox, Some(&links));
    j.call(&client, disk(&notes))
        .await
        .expect("init_thoughts_repo");
    watched.guard_links(&mut j, "setting up the real notes links nothing", &plain);
    let created = create_workstream(&mut j, &client, &project, "Code repo").await;
    watched.guard_links(&mut j, "a new workstream links nothing", &plain);
    let id = text(&created, "/item/id");
    let watched = Watched::new(&sandbox, Some(&links));
    let refused = j
        .call(&client, Request::ReprovisionWorkstream { id })
        .await
        .err();
    watched.guard_untouched(&mut j, "linked by a repair", &plain, refused);
    let extra = sandbox.fixture_repo("extra", &[("README.md", "# extra\n")]);
    let watched = Watched::new(&sandbox, Some(&links));
    let refused = j
        .call(
            &client,
            Request::ImportProject {
                path: extra.display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: Some("work".into()),
                bootstrap_user: None,
            },
        )
        .await
        .err();
    let clean = refused
        .as_ref()
        .is_some_and(|e| e.code == "not_a_thoughts_repo" && !e.message.contains("--force"));
    watched.guard_untouched(&mut j, "used to import a project", &plain, refused);
    j.guard(
        "importing against a code-repo profile uses the notes error, not CLI --force text",
        clean,
        json!({ "clean": clean }),
    );
    j.guard(
        "the workstream is made without its links",
        text(&created, "/git/thoughts") == "broken",
        json!({ "links": created["git"]["thoughts"] }),
    );

    let mapped_repo = sandbox.fixture_repo("mapped-good", &[("README.md", "# mapped\n")]);
    let mut broken_default: serde_json::Value =
        serde_json::from_str(&config).expect("parse the CLI config");
    broken_default["thoughts"]["backend"] = json!({
        "kind": "git",
        "thoughtsRepo": plain,
        "reposDir": "repos",
        "globalDir": "global",
    });
    broken_default["thoughts"]["profiles"]["good"]["backend"] = json!({
        "kind": "git",
        "thoughtsRepo": notes,
        "reposDir": "repos",
        "globalDir": "global",
    });
    broken_default["thoughts"]["repoMappings"][mapped_repo.display().to_string()] = json!({
        "repo": "mapped-good",
        "profile": "good",
    });
    std::fs::write(sandbox.cli_config(), broken_default.to_string())
        .expect("write broken default with mapped good profile");
    let imported = j
        .call(
            &client,
            Request::ImportProject {
                path: mapped_repo.display().to_string(),
                branch: None,
                directory_name: None,
                thoughts_dir: None,
                profile: None,
                bootstrap_user: None,
            },
        )
        .await;
    j.guard(
        "importing a repo already mapped to a good profile succeeds even when the default notes folder is a code repo",
        imported.is_ok(),
        json!({ "imported": imported.is_ok(), "error": imported.err().map(|e| e.message) }),
    );
    let _ = j
        .call(
            &client,
            Request::RemoveProject {
                path: mapped_repo.display().to_string(),
                delete_files: false,
            },
        )
        .await;
    std::fs::write(sandbox.cli_config(), config).expect("put the CLI config back");

    j.step("setup is pointed at repos the CLI takes");
    std::fs::create_dir(cloned.join("repos")).expect("add the folder the message names");
    let synced = sandbox.fixture_repo("synced", &[("todo.txt", ""), ("repos/demo/a.md", "")]);
    let sync = [
        "commit",
        "--allow-empty",
        "-m",
        "Sync thoughts - 2026-01-01",
    ];
    sandbox.git(&synced, &sync);
    let half = sandbox.home.join("half");
    let empty = sandbox.home.join("empty");
    std::fs::create_dir(&empty).expect("make a folder");
    sandbox.git(&empty, &["init", "--quiet"]);
    for (what, source, picked) in [
        ("both folders", disk(&cloned), &cloned),
        ("one folder and a sync commit", clone(&synced, &half), &half),
        ("nothing in it", disk(&empty), &empty),
    ] {
        let taken = j.call(&client, source).await;
        let full = |path: &Path| std::fs::canonicalize(path).ok();
        let linked = full(&links.join("shared"))
            .zip(full(picked))
            .is_some_and(|(shared, root)| shared.starts_with(root));
        j.guard(
            &format!("a repo with {what} is taken, and the project links to it"),
            taken.is_ok() && linked,
            json!({ "linked": linked, "refused": taken.err().map(|e| e.message) }),
        );
    }
    j.finish();
}

struct Watched<'a> {
    sandbox: &'a Sandbox,
    links: Option<&'a Path>,
    before: (Option<String>, serde_json::Value),
}

impl<'a> Watched<'a> {
    fn new(sandbox: &'a Sandbox, links: Option<&'a Path>) -> Self {
        let before = Self::read(sandbox, links);
        Self {
            sandbox,
            links,
            before,
        }
    }

    fn read(sandbox: &Sandbox, links: Option<&Path>) -> (Option<String>, serde_json::Value) {
        (
            sandbox.read(&sandbox.cli_config()),
            links.map_or(json!(null), |links| sandbox.listing(links)),
        )
    }

    fn as_committed(&self, repo: &Path) -> bool {
        let tracked = self.sandbox.git(repo, &["ls-tree", "--name-only", "HEAD"]);
        let on_disk = names_in(repo);
        self.sandbox
            .git(repo, &["status", "--porcelain", "--ignored"])
            .is_empty()
            && self.sandbox.git(repo, &["rev-list", "--count", "HEAD"]) == "1"
            && on_disk
                .iter()
                .filter(|name| *name != ".git")
                .eq(tracked.lines())
    }

    fn guard_untouched(
        &self,
        j: &mut Journey,
        how: &str,
        picked: &Path,
        refused: Option<WireError>,
    ) {
        let (config, links) = Self::read(self.sandbox, self.links);
        let repo = self.as_committed(picked);
        let (config, links) = (config == self.before.0, links == self.before.1);
        j.guard(
            &format!("a code repo {how} is refused, and nothing changes"),
            refused.is_some() && repo && config && links,
            json!({
                "refused": refused.map(|e| json!({ "code": e.code, "message": e.message, "remedy": e.remedy })),
                "repo_untouched": repo,
                "config_untouched": config,
                "links_untouched": links,
            }),
        );
    }

    fn guard_links(&self, j: &mut Journey, what: &str, code: &Path) {
        let links = Self::read(self.sandbox, self.links).1 == self.before.1;
        let repo = self.as_committed(code);
        j.guard(
            &format!("{what} in the code repo"),
            repo && links,
            json!({ "repo_untouched": repo, "links_untouched": links }),
        );
    }
}

fn setup(source: ThoughtsSource) -> Request {
    Request::InitThoughtsRepo {
        user: "e2e".into(),
        source,
    }
}

fn disk(path: &Path) -> Request {
    setup(ThoughtsSource::Disk {
        path: path.display().to_string(),
    })
}

fn create(path: &Path) -> Request {
    setup(ThoughtsSource::Create {
        path: path.display().to_string(),
    })
}

fn clone(from: &Path, to: &Path) -> Request {
    setup(ThoughtsSource::Clone {
        url: from.display().to_string(),
        location: Some(to.display().to_string()),
    })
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
