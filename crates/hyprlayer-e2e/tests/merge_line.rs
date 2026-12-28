use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_core::WorktreeMode;
use hyprlayer_core::models::merge_line::MergePlace;
use hyprlayer_e2e::fake_gh::{self, FakePr, open_pr};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{
    Journey, Request, RuntimeEvent, Sandbox, Server, Value, events_until, json, text,
};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::events::TARGETED_EVENTS;

const IO: Duration = Duration::from_secs(20);

struct Github {
    state: PathBuf,
    repo: PathBuf,
}

fn stage(sandbox: &mut Sandbox, files: &[(&str, &str)]) -> Github {
    let state = fake_gh::stage(sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let repo = sandbox.fixture_repo("demo", files);
    fake_gh::github(sandbox, &state, &repo);
    Github { state, repo }
}

fn pending() -> Vec<Value> {
    vec![
        json!({ "__typename": "CheckRun", "name": "ci", "status": "IN_PROGRESS",
        "conclusion": null, "detailsUrl": "https://github.com/e2e/demo/actions/runs/1/job/1" }),
    ]
}

impl Github {
    fn push(&self, sandbox: &Sandbox, branch: &str, onto: &str, files: &[(&str, &str)]) {
        let git = |args: &[&str]| sandbox.git(&self.repo, args);
        git(&["checkout", "--quiet", "-B", branch, onto]);
        for (path, content) in files {
            std::fs::write(self.repo.join(path), content).expect("write a file");
        }
        git(&["add", "--all"]);
        git(&[
            "commit",
            "--quiet",
            "--message",
            &format!("Work on {branch}"),
        ]);
        git(&["push", "--quiet", "--force", "origin", branch]);
        git(&["checkout", "--quiet", "main"]);
    }
}

async fn announce(j: &mut Journey, c: &RpcClient) {
    j.call(
        c,
        Request::AnnounceClient {
            client_id: "desktop".into(),
            device: "device".into(),
            capabilities: TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        },
    )
    .await
    .expect("announce_client");
}

fn changed(event: &RuntimeEvent) -> bool {
    matches!(event, RuntimeEvent::MergeLineChanged { target, .. } if target == "main")
}

async fn workstream(j: &mut Journey, c: &RpcClient, project: &str, branch: &str) -> String {
    let view = j
        .call(
            c,
            Request::CreateWorkstream {
                project_path: project.to_string(),
                title: branch.to_string(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some(branch.to_string()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create_workstream");
    let id = text(&view, "/item/id");
    j.alias(&id, format!("$WS_{}", branch.to_uppercase()));
    id
}

async fn join(j: &mut Journey, c: &RpcClient, id: &str, place: MergePlace) -> Value {
    j.call(
        c,
        Request::JoinMergeLine {
            workstream_id: id.to_string(),
            place,
            method: None,
        },
    )
    .await
    .unwrap_or_else(|e| json!({ "code": e.code }))
}

async fn lines(j: &mut Journey, c: &RpcClient, project: &str) -> Value {
    j.call(
        c,
        Request::ListMergeLines {
            project_path: project.to_string(),
        },
    )
    .await
    .expect("list_merge_lines")
}

fn titles(line: &Value, part: &str) -> Vec<String> {
    line[part]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| text(e, "/title"))
        .collect()
}

fn after(id: &str) -> MergePlace {
    MergePlace::After {
        workstream_id: id.to_string(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_order() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_order", &sandbox);
    for (at, branch) in ["one", "two", "three"].into_iter().enumerate() {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        let pr = FakePr {
            checks: pending(),
            ..FakePr::new(at as u32 + 1, "OPEN")
        };
        open_pr(&gh.state, branch, pr);
    }
    gh.push(&sandbox, "upper", "one", &[("upper", "work\n")]);
    let pr = FakePr {
        base: "one",
        checks: pending(),
        ..FakePr::new(4, "OPEN")
    };
    open_pr(&gh.state, "upper", pr);

    let server = Server::start(&sandbox).await;
    let c = server.client();
    let mut events = c.take_events().expect("the client's runtime events");
    announce(&mut j, &c).await;
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;

    j.step("workstreams join at the back, a stacked one behind its base");
    let one = workstream(&mut j, &c, &project, "one").await;
    let two = workstream(&mut j, &c, &project, "two").await;
    let three = workstream(&mut j, &c, &project, "three").await;
    let upper = workstream(&mut j, &c, &project, "upper").await;
    let early = join(&mut j, &c, &upper, MergePlace::Back).await;
    let empty = lines(&mut j, &c, &project).await;
    j.guard(
        "a stacked pull request is refused while its base isn't in line",
        text(&early, "/code") == "merge_base_not_in_line" && empty == json!([]),
        json!({ "code": early["code"], "lines": empty }),
    );
    for id in [&one, &two, &three] {
        join(&mut j, &c, id, MergePlace::Back).await;
    }
    let announced = events_until(&mut events, IO, changed)
        .await
        .last()
        .is_some_and(changed);
    let preview = j
        .call(
            &c,
            Request::PreviewMergeJoin {
                workstream_id: upper.clone(),
            },
        )
        .await
        .expect("preview_merge_join");
    j.guard(
        "joining is announced, and a preview names the places a stacked one can take",
        announced
            && preview["places"] == json!({ "next": false, "after": [one, two, three] })
            && preview["target"] == json!("main")
            && preview["method"] == json!("squash"),
        json!({ "announced": announced, "preview": preview }),
    );
    let line = join(&mut j, &c, &upper, after(&one)).await;
    j.guard(
        "it joins right behind the one named, and says what it sits on",
        titles(&line, "inLine") == ["one", "upper", "two", "three"]
            && line.pointer("/inLine/1/stackedOn/title") == Some(&json!("one"))
            && line.pointer("/inLine/3/state/place") == Some(&json!(4)),
        json!({ "inLine": titles(&line, "inLine") }),
    );

    j.step("the order changes, but never above a base");
    let mut moved = Vec::new();
    for (id, place) in [
        (&three, MergePlace::Next),
        (&upper, MergePlace::Next),
        (&one, MergePlace::Back),
        (&upper, MergePlace::Back),
    ] {
        let line = j
            .call(
                &c,
                Request::MoveMergeEntry {
                    workstream_id: id.clone(),
                    place,
                },
            )
            .await;
        moved.push(match line {
            Ok(line) => json!(titles(&line, "inLine")),
            Err(e) => json!(e.code),
        });
    }
    j.guard(
        "next and back work; a place above its base, or a base below what sits on it, is refused",
        moved
            == [
                json!(["three", "one", "upper", "two"]),
                json!("merge_above_base"),
                json!("merge_above_base"),
                json!(["three", "one", "two", "upper"]),
            ],
        json!({ "moved": moved }),
    );

    j.step("a restarted server still holds the line");
    drop(events);
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let line = lines(&mut j, &c, &project).await;
    j.guard(
        "the order is what it was",
        titles(&line[0], "inLine") == ["three", "one", "two", "upper"],
        json!({ "inLine": titles(&line[0], "inLine") }),
    );

    j.step("taking a base out takes out what sits on it; an archived base leaves it waiting");
    let taken = j
        .call(
            &c,
            Request::TakeOutMergeEntry {
                workstream_id: one.clone(),
            },
        )
        .await
        .expect("take_out_merge_entry");
    join(&mut j, &c, &one, MergePlace::Back).await;
    join(&mut j, &c, &upper, MergePlace::Back).await;
    j.call(
        &c,
        Request::ArchiveWorkstream {
            id: one.clone(),
            skip_scripts: true,
        },
    )
    .await
    .expect("archive_workstream");
    let line = lines(&mut j, &c, &project).await;
    j.guard(
        "both leave together, and the one left without its base says so",
        titles(&taken, "inLine") == ["three", "two"]
            && titles(&line[0], "inLine") == ["three", "two"]
            && line[0].pointer("/out/0/state/kind") == Some(&json!("waits_for_base")),
        json!({ "taken": titles(&taken, "inLine"), "out": titles(&line[0], "out"),
            "waitsFor": line[0].pointer("/out/0/state/base/title") }),
    );
    server.shutdown(&c).await;
    j.finish();
}
