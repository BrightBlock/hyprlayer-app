use std::path::PathBuf;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use tokio::sync::mpsc::Receiver;

use hyprlayer_core::models::merge_line::{MergeApproval, MergePlace};
use hyprlayer_core::models::workstream::MergeMethod;
use hyprlayer_core::models::{AgentControlLevel, PermissionMode, UiRequest};
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::settings::LeadPermissionMode;
use hyprlayer_core::{Harness, SessionEvent, Stage, WorktreeMode};
use hyprlayer_e2e::agent_stub::{set_level, tool_failed, tool_text, update_settings};
use hyprlayer_e2e::fake_gh::{self, FakePr, open_pr};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::leads::{import, lead_mcp, message_lead, parsed, token as agent_token};
use hyprlayer_e2e::shell::{alive, force_kill};
use hyprlayer_e2e::{
    Journey, Request, RuntimeEvent, Sandbox, Server, Value, events_until, json, text,
};
use hyprlayer_e2e::{eventually, goal_stub};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::events::TARGETED_EVENTS;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(20);
const MERGES: Duration = Duration::from_secs(90);

const CHECK: &str = if cfg!(windows) {
    "Add-Content \"$env:HL_PROJECT_PATH/../checks.log\" run\nif (Test-Path bad) { 'BAD ' + 'FILE'; exit 1 }\nif ((Test-Path half1) -and (Test-Path half2)) { 'TWO ' + 'HALVES'; exit 1 }"
} else {
    "echo run >> \"$HL_PROJECT_PATH/../checks.log\"\nif [ -f bad ]; then printf 'BAD %s\\n' FILE; exit 1; fi\nif [ -f half1 ] && [ -f half2 ]; then printf 'TWO %s\\n' HALVES; exit 1; fi"
};

const OVERLAY_CHECK: &str = if cfg!(windows) {
    "if ($env:HL_TEST_OVERLAY) { Add-Content \"$env:HL_PROJECT_PATH/../overlay-seen.txt\" $env:HL_TEST_OVERLAY } else { Add-Content \"$env:HL_PROJECT_PATH/../overlay-seen.txt\" missing }"
} else {
    "printf '%s' \"${HL_TEST_OVERLAY:-missing}\" > \"$HL_PROJECT_PATH/../overlay-seen.txt\""
};

const HELD_CHECK: &str = if cfg!(windows) {
    "$at = \"$env:HL_PROJECT_PATH/..\"\nAdd-Content \"$at/ran.log\" first\nwhile (Test-Path \"$at/hold\") { Start-Sleep -Milliseconds 100 }"
} else {
    "at=\"$HL_PROJECT_PATH/..\"\necho first >> \"$at/ran.log\"\nwhile [ -f \"$at/hold\" ]; do sleep 0.1; done"
};

struct Github {
    state: PathBuf,
    repo: PathBuf,
    bare: PathBuf,
}

fn stage(sandbox: &mut Sandbox, files: &[(&str, &str)]) -> Github {
    let state = fake_gh::stage(sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let repo = sandbox.fixture_repo("demo", files);
    let bare = fake_gh::github(sandbox, &state, &repo);
    Github { state, repo, bare }
}

fn pending() -> Vec<Value> {
    vec![
        json!({ "__typename": "CheckRun", "name": "ci", "status": "IN_PROGRESS",
        "conclusion": null, "detailsUrl": "https://github.com/e2e/demo/actions/runs/1/job/1" }),
    ]
}

fn ready(number: u32) -> FakePr {
    FakePr {
        merge_state: "CLEAN",
        ..FakePr::new(number, "OPEN")
    }
}

fn not_yet(number: u32) -> FakePr {
    FakePr {
        merge_state: "BLOCKED",
        checks: pending(),
        ..FakePr::new(number, "OPEN")
    }
}

fn ran(name: &str, conclusion: &str, second: u32) -> Value {
    json!({ "__typename": "CheckRun", "name": name, "status": "COMPLETED",
        "conclusion": conclusion, "startedAt": format!("2026-12-29T10:00:{second:02}Z"),
        "detailsUrl": "https://github.com/e2e/demo/actions/runs/1/job/1" })
}

fn running(name: &str, second: u32) -> Value {
    json!({ "__typename": "CheckRun", "name": name, "status": "IN_PROGRESS", "conclusion": null,
        "startedAt": format!("2026-12-29T10:00:{second:02}Z"),
        "detailsUrl": "https://github.com/e2e/demo/actions/runs/1/job/1" })
}

fn with_checks(number: u32, checks: Vec<Value>) -> FakePr {
    FakePr {
        merge_state: "UNSTABLE",
        checks,
        ..FakePr::new(number, "OPEN")
    }
}

impl Github {
    fn on_main(&self, sandbox: &Sandbox) -> Vec<String> {
        sandbox
            .git(&self.bare, &["ls-tree", "--name-only", "main"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn tip(&self, sandbox: &Sandbox, branch: &str) -> String {
        sandbox.git(&self.bare, &["rev-parse", branch])
    }

    fn aside(&self, sandbox: &Sandbox, files: &[(&str, &str)]) -> String {
        sandbox.git(
            &self.repo,
            &["fetch", "--quiet", "--refmap=", "origin", "main"],
        );
        self.push(sandbox, "aside", "FETCH_HEAD", files);
        self.tip(sandbox, "aside")
    }

    fn checks(&self) -> usize {
        let log = self.repo.with_file_name("checks.log");
        std::fs::read_to_string(log).map_or(0, |log| log.lines().count())
    }

    fn asked(&self, call: &str) -> Vec<String> {
        std::fs::read_to_string(self.state.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with(call))
            .map(str::to_string)
            .collect()
    }

    fn beside(&self, name: &str) -> PathBuf {
        self.repo.with_file_name(name)
    }

    fn settings(&self, check: Option<&str>, copy: &[&str]) {
        let dir = self.repo.join(".hyprlayer");
        std::fs::create_dir_all(&dir).expect("create the settings folder");
        let check = check.map_or(String::new(), |c| {
            format!("[scripts]\ncheck = {}\n", json!(c))
        });
        let text = format!("{check}[worktree]\ncopy = {}\n", json!(copy));
        std::fs::write(dir.join("settings.toml"), text).expect("write the settings");
    }

    fn push(&self, sandbox: &Sandbox, branch: &str, onto: &str, files: &[(&str, &str)]) {
        let git = |args: &[&str]| sandbox.git(&self.repo, args);
        git(&["checkout", "--quiet", "--detach", onto]);
        for (path, content) in files {
            std::fs::write(self.repo.join(path), content).expect("write a file");
        }
        let paths = files.iter().map(|(path, _)| *path);
        git(&["add"].into_iter().chain(paths).collect::<Vec<_>>());
        git(&[
            "commit",
            "--quiet",
            "--message",
            &format!("Work on {branch}"),
        ]);
        let there = format!("HEAD:refs/heads/{branch}");
        git(&["push", "--quiet", "--force", "origin", &there]);
        if !sandbox.branch_exists(&self.repo, branch) {
            git(&["branch", branch]);
        }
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
    join_by(j, c, id, place, None).await
}

async fn join_by(
    j: &mut Journey,
    c: &RpcClient,
    id: &str,
    place: MergePlace,
    method: Option<MergeMethod>,
) -> Value {
    j.call(
        c,
        Request::JoinMergeLine {
            workstream_id: id.to_string(),
            place,
            method,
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

fn kind(line: &Value, title: &str) -> String {
    ["inLine", "out"]
        .iter()
        .flat_map(|part| line[part].as_array().into_iter().flatten())
        .find(|e| e["title"] == json!(title))
        .map(|e| text(e, "/state/kind"))
        .unwrap_or_default()
}

fn entry<'a>(line: &'a Value, title: &str) -> &'a Value {
    ["inLine", "out"]
        .iter()
        .flat_map(|part| line[part].as_array().into_iter().flatten())
        .find(|e| e["title"] == json!(title))
        .unwrap_or(&Value::Null)
}

async fn until(c: &RpcClient, project: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + MERGES;
    loop {
        let lines = c
            .list_merge_lines(project.to_string())
            .await
            .expect("list_merge_lines");
        let line = serde_json::to_value(lines.first()).expect("encode the line");
        if done(&line) || tokio::time::Instant::now() > deadline {
            return line;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn token(line: &Value) -> String {
    text(line, "/groups/0/needsOk")
}

async fn approve(c: &RpcClient, project: &str, token: &str) -> Result<Value, String> {
    c.approve_merge_group(
        project.to_string(),
        "main".into(),
        MergeApproval(token.to_string()),
    )
    .await
    .map(|line| json!(line))
    .map_err(|e| e.code)
}

async fn set_check(j: &mut Journey, c: &RpcClient, project: &str, check: Option<&str>) {
    j.call(
        c,
        Request::SetScripts {
            project_path: project.to_string(),
            scripts: ScriptSettings {
                check: check.map(str::to_string),
                ..Default::default()
            },
        },
    )
    .await
    .expect("set_scripts");
}

async fn look_again(c: &RpcClient, project: &str) {
    resume(c, project, &Value::Null)
        .await
        .expect("resume_merge_line");
}

async fn resume(c: &RpcClient, project: &str, shown: &Value) -> Result<Value, String> {
    let approval = shown["state"]["approval"].as_str();
    c.resume_merge_line(
        project.to_string(),
        "main".into(),
        approval.map(|token| MergeApproval(token.to_string())),
    )
    .await
    .map(|line| json!(line))
    .map_err(|e| e.code)
}

async fn queue_notices(events: &mut Receiver<RuntimeEvent>, within: Duration) -> Vec<Value> {
    (events_until(events, within, |_| false).await.into_iter())
        .filter_map(|e| match e {
            RuntimeEvent::UiRequested {
                request: request @ UiRequest::Notify { .. },
            } => serde_json::to_value(request).ok(),
            _ => None,
        })
        .collect()
}

fn stopped(line: &Value) -> bool {
    line["state"]["kind"] == json!("stopped")
}

async fn nudge(c: &RpcClient, id: &str) {
    c.move_merge_entry(id.to_string(), MergePlace::Back)
        .await
        .expect("move_merge_entry");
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

    j.step("a draft pull request preview is refused as draft");
    gh.push(&sandbox, "draft", "main", &[("draft", "work\n")]);
    open_pr(
        &gh.state,
        "draft",
        FakePr {
            is_draft: true,
            ..ready(5)
        },
    );
    let draft = workstream(&mut j, &c, &project, "draft").await;
    let draft_preview = j
        .call(
            &c,
            Request::PreviewMergeJoin {
                workstream_id: draft.clone(),
            },
        )
        .await
        .expect("preview_merge_join for draft");
    let draft_join = join(&mut j, &c, &draft, MergePlace::Back).await;
    j.guard(
        "preview and join distinguish draft pull requests from closed ones",
        draft_preview["refusal"] == json!("draft") && text(&draft_join, "/code") == "merge_draft",
        json!({ "preview": draft_preview["refusal"], "join": draft_join["code"] }),
    );

    j.step("detached HEAD or a missing worktree is never recorded as merged under the wrong ref");
    let set_auto = |auto: bool| {
        let c = c.clone();
        async move {
            let mut s = c.get_app_settings().await.expect("get_app_settings");
            s.git.automerge = auto;
            c.set_app_settings(s).await.expect("set_app_settings");
        }
    };
    set_auto(false).await;
    for (id, branch) in [(&three, "three"), (&two, "two")] {
        let _ = c.take_out_merge_entry(id.clone()).await;
        let _ = branch;
    }
    gh.push(&sandbox, "detached", "main", &[("detached", "work\n")]);
    gh.push(&sandbox, "gonewt", "main", &[("gonewt", "work\n")]);
    open_pr(&gh.state, "detached", ready(6));
    open_pr(&gh.state, "gonewt", ready(7));
    let ws_det_view = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "detached".into(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some("detached".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create detached ws");
    let ws_det = text(&ws_det_view, "/item/id");
    let ws_det_path = PathBuf::from(text(&ws_det_view, "/item/worktreePath"));
    let ws_gone_view = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "gonewt".into(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some("gonewt".into()),
                branch_prefix: None,
            },
        )
        .await
        .expect("create gonewt ws");
    let ws_gone = text(&ws_gone_view, "/item/id");
    let ws_gone_path = PathBuf::from(text(&ws_gone_view, "/item/worktreePath"));
    join(&mut j, &c, &ws_det, MergePlace::Back).await;
    join(&mut j, &c, &ws_gone, MergePlace::Back).await;
    let line = until(&c, &project, |line| {
        !token(line).is_empty() && entry(line, "detached")["state"]["kind"] == json!("needs_ok")
    })
    .await;
    sandbox.git(&ws_det_path, &["checkout", "--quiet", "--detach", "HEAD"]);
    sandbox.git(
        &gh.repo,
        &[
            "worktree",
            "remove",
            "--force",
            &ws_gone_path.to_string_lossy(),
        ],
    );
    c.set_foreground(false).await.expect("unfocus");
    approve(&c, &project, &token(&line))
        .await
        .expect("approve detached+gone");
    until(&c, &project, |line| {
        kind(line, "detached") == "merged" && kind(line, "gonewt") == "merged"
    })
    .await;
    let list_after = c
        .list_workstreams(project.clone(), false)
        .await
        .expect("list workstreams after detached+gone");
    let obs_state = |id: &str| {
        list_after
            .iter()
            .find(|w| w.item.id == id)
            .and_then(|w| w.item.observed_pr.map(|o| o.state))
    };
    let det_not_merged = obs_state(&ws_det) != Some(hyprlayer_core::pr::PrState::Merged);
    let gone_not_merged = obs_state(&ws_gone) != Some(hyprlayer_core::pr::PrState::Merged);
    j.guard(
        "detached HEAD and removed worktree do not record Merged directly into PR cache",
        det_not_merged && gone_not_merged,
        json!({ "detachedNotMerged": det_not_merged, "goneNotMerged": gone_not_merged }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_clean_group() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_clean_group", &sandbox);
    let branches = ["one", "two", "three"];
    for (at, branch) in branches.into_iter().enumerate() {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        open_pr(&gh.state, branch, not_yet(at as u32 + 1));
    }
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let mut events = c.take_events().expect("the client's runtime events");
    announce(&mut j, &c).await;
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(CHECK)).await;

    j.step("three pull requests are checked once, together, and wait for the OK");
    set_check(&mut j, &c, &project, None).await;
    let kept = c.get_scripts(project.clone()).await.expect("get_scripts");
    let methods = [MergeMethod::Squash, MergeMethod::Merge, MergeMethod::Rebase];
    let mut ids = Vec::new();
    for (branch, method) in branches.into_iter().zip(methods) {
        let id = workstream(&mut j, &c, &project, branch).await;
        join_by(&mut j, &c, &id, MergePlace::Back, Some(method)).await;
        ids.push(id);
    }
    for (at, branch) in branches.into_iter().enumerate() {
        open_pr(&gh.state, branch, ready(at as u32 + 1));
    }
    nudge(&c, &ids[2]).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let first = token(&line);
    j.guard(
        "one run covers the group, and nothing merged without the OK",
        line["groups"][0]["workstreamIds"] == json!(ids)
            && branches.iter().all(|b| kind(&line, b) == "needs_ok")
            && gh.checks() == 1
            && fake_gh::merges(&gh.state).is_empty(),
        json!({ "checks": gh.checks(), "merges": fake_gh::merges(&gh.state) }),
    );
    j.guard(
        "an app that doesn't know the check command leaves it as it was",
        kept.check.as_deref() == Some(CHECK),
        json!({ "kept": kept.check.is_some() }),
    );

    j.step("an OK for other commits is refused");
    gh.push(&sandbox, "three", "main", &[("three", "more\n")]);
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        !token(line).is_empty() && token(line) != first
    })
    .await;
    let stale = approve(&c, &project, &first).await;
    j.guard(
        "the push voids the group, and the old OK doesn't count for the new one",
        stale == Err("merge_approval_outdated".into())
            && fake_gh::merges(&gh.state).is_empty()
            && gh.checks() == 2,
        json!({ "stale": stale.err(), "checks": gh.checks() }),
    );

    j.step("one OK merges the group in order, each its own way");
    let before_merge = c
        .workstream_pr_status(ids[0].clone())
        .await
        .expect("workstream_pr_status before merge");
    c.set_foreground(false).await.expect("set_foreground false");
    approve(&c, &project, &token(&line)).await.expect("approve");
    let line = until(&c, &project, |line| {
        branches.iter().all(|b| kind(line, b) == "merged")
    })
    .await;
    let merged_event = events_until(&mut events, IO, |e| {
        matches!(e, RuntimeEvent::PrStatusChanged { workstream_id, .. } if *workstream_id == ids[0])
    })
    .await
    .last()
    .is_some_and(|e| {
        matches!(e, RuntimeEvent::PrStatusChanged { workstream_id, .. } if *workstream_id == ids[0])
    });
    let calls_before_read = std::fs::read_to_string(gh.state.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .count();
    let after_merge = c
        .workstream_pr_status(ids[0].clone())
        .await
        .expect("workstream_pr_status after merge");
    let calls_after_read = std::fs::read_to_string(gh.state.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .count();
    let log = std::fs::read_to_string(gh.state.join("calls.log")).expect("read the gh calls");
    let asked: Vec<&str> = log.lines().filter(|l| l.starts_with("pr merge")).collect();
    let pinned = asked.iter().all(|l| {
        l.contains("--match-head-commit") && !l.contains("--auto") && !l.contains("--admin")
    });
    let after_merged = matches!(
        after_merge,
        hyprlayer_core::pr::PrLookup::Found { ref pr }
            if pr.state == hyprlayer_core::pr::PrState::Merged
    );
    j.guard(
        "GitHub was asked once for each, pinned to its commit, and the target holds all three",
        fake_gh::merges(&gh.state) == ["#1 --squash main", "#2 --merge main", "#3 --rebase main"]
            && asked.len() == 3
            && pinned
            && titles(&line, "inLine").is_empty()
            && branches.iter().all(|b| gh.on_main(&sandbox).contains(&b.to_string())),
        json!({ "merges": fake_gh::merges(&gh.state), "pinned": pinned, "main": gh.on_main(&sandbox) }),
    );
    j.guard(
        "while unfocused, the queue passes Merged to the PR cache and notifies without extra GitHub calls",
        matches!(
            before_merge,
            hyprlayer_core::pr::PrLookup::Found { ref pr }
                if pr.state == hyprlayer_core::pr::PrState::Open
        ) && merged_event
            && after_merged
            && calls_after_read == calls_before_read,
        json!({
            "mergedEvent": merged_event,
            "afterMerged": after_merged,
            "extraCalls": calls_after_read.saturating_sub(calls_before_read),
        }),
    );
    j.guard(
        "the last tree was the one checked, so the target needs no run of its own",
        gh.checks() == 2,
        json!({ "checks": gh.checks() }),
    );
    let kept = || {
        let refs = sandbox.git(&gh.repo, &["for-each-ref", "refs/hyprlayer"]);
        let trees = sandbox.worktrees(&gh.repo);
        !refs.is_empty() || trees.iter().any(|path| path.contains("merge-lines"))
    };
    let cleaned = eventually(IO, || !kept()).await;
    j.guard(
        "with nothing left in line, its own checkout and ref are gone from the repository",
        cleaned,
        json!({ "cleaned": cleaned }),
    );

    j.step(
        "when the PR watcher sees checks finish on a waiting PR, the queue wakes well before 60s",
    );
    gh.push(&sandbox, "woke", "main", &[("woke", "work\n")]);
    open_pr(&gh.state, "woke", not_yet(4));
    let woke = workstream(&mut j, &c, &project, "woke").await;
    join(&mut j, &c, &woke, MergePlace::Back).await;
    let waiting = until(&c, &project, |line| {
        entry(line, "woke")["githubChecksPending"] == json!(true)
    })
    .await;
    c.set_env_overlay(std::collections::BTreeMap::new())
        .await
        .expect("set_env_overlay");
    c.watch_worktree(Some(woke.clone()))
        .await
        .expect("watch_worktree");
    c.set_foreground(true).await.expect("set_foreground true");
    let _ = events_until(&mut events, IO, |e| {
        matches!(e, RuntimeEvent::PrStatusChanged { workstream_id, .. } if *workstream_id == woke)
    })
    .await;
    let started_wait = std::time::Instant::now();
    open_pr(&gh.state, "woke", ready(4));
    let woken = until(&c, &project, |line| !token(line).is_empty()).await;
    let woke_secs = started_wait.elapsed().as_secs_f64();
    j.guard(
        "PR watcher wakes the queue on checks passing without waiting for the 60s timer",
        entry(&waiting, "woke")["githubChecksPending"] == json!(true)
            && kind(&woken, "woke") == "needs_ok"
            && woke_secs < 25.0,
        json!({ "woke": kind(&woken, "woke"), "under25s": woke_secs < 25.0 }),
    );
    c.take_out_merge_entry(woke.clone())
        .await
        .expect("take out woke");

    j.step(
        "after a restart, an early PR wake waits for the client environment before running checks",
    );
    set_check(&mut j, &c, &project, Some(OVERLAY_CHECK)).await;
    let overlay_marker = gh.beside("overlay-seen.txt");
    let _ = std::fs::remove_file(&overlay_marker);
    gh.push(&sandbox, "earlyenv", "main", &[("earlyenv", "work\n")]);
    open_pr(&gh.state, "earlyenv", not_yet(5));
    let early = workstream(&mut j, &c, &project, "earlyenv").await;
    join(&mut j, &c, &early, MergePlace::Back).await;
    until(&c, &project, |line| {
        entry(line, "earlyenv")["githubChecksPending"] == json!(true)
    })
    .await;
    drop(events);
    server.shutdown(&c).await;

    let server = Server::start(&sandbox).await;
    let c = server.client();
    let mut events = c.take_events().expect("events after restart");
    announce(&mut j, &c).await;
    c.watch_worktree(Some(early.clone()))
        .await
        .expect("watch_worktree after restart");
    c.set_foreground(true)
        .await
        .expect("set_foreground after restart");
    let _ = events_until(&mut events, IO, |e| {
        matches!(e, RuntimeEvent::PrStatusChanged { workstream_id, .. } if *workstream_id == early)
    })
    .await;
    open_pr(&gh.state, "earlyenv", ready(5));
    let got_ready_event = !events_until(&mut events, IO, |e| {
        matches!(e, RuntimeEvent::PrStatusChanged { workstream_id, .. } if *workstream_id == early)
    })
    .await
    .is_empty();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let ran_before_overlay = overlay_marker.exists();
    let mut overlay = std::collections::BTreeMap::new();
    overlay.insert("HL_TEST_OVERLAY".to_string(), "arrived".to_string());
    c.set_env_overlay(overlay)
        .await
        .expect("deliver env overlay");
    let after_overlay = until(&c, &project, |line| !token(line).is_empty()).await;
    let seen_overlay = std::fs::read_to_string(&overlay_marker)
        .unwrap_or_default()
        .trim()
        .to_string();
    j.guard(
        "early PR wake does not run checks before the client environment arrives, then runs with it",
        got_ready_event
            && !ran_before_overlay
            && kind(&after_overlay, "earlyenv") == "needs_ok"
            && seen_overlay == "arrived",
        json!({
            "gotReadyEvent": got_ready_event,
            "ranBeforeOverlay": ran_before_overlay,
            "state": kind(&after_overlay, "earlyenv"),
            "seenOverlay": seen_overlay,
        }),
    );
    drop(events);
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_bad_ones_go_out() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_bad_ones_go_out", &sandbox);
    let work: [(&'static str, &[(&str, &str)]); 6] = [
        ("one", &[("shared", "one\n")]),
        ("clash", &[("shared", "clash\n")]),
        ("half1", &[("half1", "")]),
        ("bad", &[("bad", "")]),
        ("half2", &[("half2", "")]),
        ("last", &[("last", "work\n")]),
    ];
    for (at, (branch, files)) in work.into_iter().enumerate() {
        gh.push(&sandbox, branch, "main", files);
        open_pr(&gh.state, branch, not_yet(at as u32 + 1));
    }
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(CHECK)).await;

    j.step("a conflict, a failing one and the later half of a bad pair go out");
    let mut ids = Vec::new();
    for (branch, _) in work {
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
        ids.push(id);
    }
    for (at, (branch, _)) in work.into_iter().enumerate() {
        open_pr(&gh.state, branch, ready(at as u32 + 1));
    }
    nudge(&c, &ids[5]).await;
    let mut line = until(&c, &project, |line| !token(line).is_empty()).await;
    let mut groups = vec![titles(&line, "inLine")];
    approve(&c, &project, &token(&line)).await.expect("approve");
    for _ in 0..3 {
        line = until(&c, &project, |line| {
            !token(line).is_empty() || titles(line, "inLine").is_empty()
        })
        .await;
        if token(&line).is_empty() {
            break;
        }
        groups.push(titles(&line, "inLine"));
        let _ = approve(&c, &project, &token(&line)).await;
        until(&c, &project, |line| token(line).is_empty()).await;
    }
    let out = |title: &str| entry(&line, title)["state"].clone();
    j.guard(
        "the conflict names the one ahead of it and the file",
        out("clash")["kind"] == json!("conflict")
            && out("clash")["with"]["title"] == json!("one")
            && out("clash")["files"] == json!(["shared"]),
        json!({ "with": out("clash")["with"]["title"], "files": out("clash")["files"] }),
    );
    j.guard(
        "each failure carries the check and the end of its output",
        out("bad")["kind"] == json!("failed")
            && text(&out("bad"), "/outputTail").contains("BAD FILE")
            && out("half2")["kind"] == json!("failed")
            && text(&out("half2"), "/outputTail").contains("TWO HALVES"),
        json!({ "bad": out("bad")["outputTail"], "half2": out("half2")["outputTail"] }),
    );
    j.guard(
        "the good ones merged in order",
        fake_gh::merges(&gh.state) == ["#1 --squash main", "#3 --squash main", "#6 --squash main"],
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("a fixed one goes back in line by itself");
    gh.push(&sandbox, "bad", "main", &[("fixed", "work\n")]);
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    approve(&c, &project, &token(&line)).await.expect("approve");
    let line = until(&c, &project, |line| kind(line, "bad") == "merged").await;
    j.guard(
        "its new commit was checked and merged; the others stay out",
        kind(&line, "bad") == "merged"
            && kind(&line, "clash") == "conflict"
            && kind(&line, "half2") == "failed",
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("a failed one is put back while a GitHub check of it fails too");
    open_pr(
        &gh.state,
        "half2",
        with_checks(5, vec![ran("lint", "FAILURE", 1)]),
    );
    for _ in 0..2 {
        let read = fake_gh::calls(&gh.state, "5");
        look_again(&c, &project).await;
        eventually(IO, || fake_gh::calls(&gh.state, "5") > read).await;
    }
    join(&mut j, &c, &ids[4], MergePlace::Back).await;
    let red = until(&c, &project, |line| kind(line, "half2") == "blocked").await;
    let red = entry(&red, "half2").clone();
    open_pr(&gh.state, "half2", with_checks(5, vec![running("lint", 2)]));
    look_again(&c, &project).await;
    let after = until(&c, &project, |line| kind(line, "half2") == "waiting").await;
    let after = entry(&after, "half2").clone();
    open_pr(
        &gh.state,
        "half2",
        with_checks(5, vec![ran("lint", "SUCCESS", 2)]),
    );
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| kind(line, "half2") == "failed").await;
    j.guard(
        "the failing check shows first, then its earlier result until it is checked again",
        red["state"]["detail"] == json!("lint")
            && red["lastFailure"].is_null()
            && after["lastFailure"]["kind"] == json!("failed")
            && after["githubChecksPending"] == json!(true)
            && kind(&line, "half2") == "failed",
        json!({ "red": red["state"]["detail"], "then": after["lastFailure"]["kind"],
            "end": kind(&line, "half2") }),
    );

    j.step("a GitHub check fails on one that conflicts and on one that failed, then each gets a new push");
    let lint = |end: &str, at: u32| vec![ran("lint", end, at)];
    let both = |line: &Value, want: &dyn Fn(&str) -> bool| {
        ["clash", "half2"].iter().all(|b| want(&kind(line, b)))
    };
    let since = |line: &Value| ["clash", "half2"].map(|b| entry(line, b)["state"]["since"].clone());
    let before = since(&line);
    open_pr(&gh.state, "clash", with_checks(2, lint("FAILURE", 1)));
    open_pr(&gh.state, "half2", with_checks(5, lint("FAILURE", 1)));
    let mut kept = true;
    for _ in 0..3 {
        look_again(&c, &project).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let line = until(&c, &project, |_| true).await;
        kept &= since(&line) == before
            && kind(&line, "clash") == "conflict"
            && kind(&line, "half2") == "failed";
    }
    gh.push(&sandbox, "clash", "main", &[("calm", "work\n")]);
    gh.push(&sandbox, "half2", "main", &[("mended", "work\n")]);
    look_again(&c, &project).await;
    let first = until(&c, &project, |line| {
        both(line, &|k| k == "blocked" || k == "waiting")
    })
    .await;
    let rerun = || vec![ran("lint", "FAILURE", 1), running("lint", 2)];
    open_pr(&gh.state, "clash", with_checks(2, rerun()));
    open_pr(&gh.state, "half2", with_checks(5, rerun()));
    look_again(&c, &project).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let then = until(&c, &project, |_| true).await;
    let merged = fake_gh::merges(&gh.state).len();
    j.guard(
        "neither moves before its push, and then both wait for the check",
        kept && both(&first, &|k| k == "blocked")
            && both(&then, &|k| k == "waiting")
            && then["groups"] == json!([])
            && merged == 4,
        json!({ "kept": kept, "first": [kind(&first, "clash"), kind(&first, "half2")],
            "then": [kind(&then, "clash"), kind(&then, "half2")],
            "groups": then["groups"].as_array().map(Vec::len), "merges": merged }),
    );
    open_pr(&gh.state, "clash", with_checks(2, lint("SUCCESS", 2)));
    open_pr(&gh.state, "half2", with_checks(5, lint("SUCCESS", 2)));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        line["groups"][0]["workstreamIds"].as_array().map(Vec::len) == Some(2)
            && !token(line).is_empty()
    })
    .await;
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| both(line, &|k| k == "merged")).await;
    j.guard(
        "both merge once it passed",
        both(&line, &|k| k == "merged"),
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("a late conflict at merge time reports Conflict instead of Blocked at GitHub");
    gh.push(&sandbox, "late", "main", &[("late_shared", "late\n")]);
    open_pr(&gh.state, "late", ready(7));
    let late = workstream(&mut j, &c, &project, "late").await;
    join(&mut j, &c, &late, MergePlace::Back).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let surprise = gh.aside(&sandbox, &[("late_shared", "surprise\n")]);
    std::fs::write(gh.state.join(fake_gh::PUSH_FIRST), surprise).expect("push conflicting commit");
    let mut events = c.take_events().expect("events for late conflict");
    announce(&mut j, &c).await;
    approve(&c, &project, &token(&line)).await.expect("approve");
    let mut saw_blocked = false;
    let deadline = tokio::time::Instant::now() + MERGES;
    let late_line = loop {
        let lines = c
            .list_merge_lines(project.clone())
            .await
            .expect("list_merge_lines");
        let current = serde_json::to_value(lines.first()).expect("encode line");
        let k = kind(&current, "late");
        if k == "blocked" {
            saw_blocked = true;
        }
        if k == "conflict" || tokio::time::Instant::now() > deadline {
            break current;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), events.recv()).await;
    };
    let late_state = entry(&late_line, "late")["state"].clone();
    j.guard(
        "a surprise conflicting push on main classifies directly as conflict with its file, never blocked",
        !saw_blocked
            && late_state["kind"] == json!("conflict")
            && late_state["files"] == json!(["late_shared"]),
        json!({ "sawBlocked": saw_blocked, "state": late_state["kind"], "files": late_state["files"] }),
    );
    drop(events);
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_stack() {
    let mut sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "lifecycle", "");
    let gh = stage(&mut sandbox, &[("shared", "start\n"), ("price", "100\n")]);
    let mut j = Journey::new("merge_line_stack", &sandbox);
    gh.push(&sandbox, "lower", "main", &[("shared", "lower\n")]);
    gh.push(&sandbox, "middle", "lower", &[("middle", "work\n")]);
    gh.push(&sandbox, "upper", "middle", &[("shared", "upper\n")]);
    let stacked = |base: &'static str, pr: FakePr| FakePr { base, ..pr };
    open_pr(&gh.state, "lower", not_yet(1));
    open_pr(&gh.state, "middle", stacked("lower", not_yet(2)));
    open_pr(&gh.state, "upper", stacked("middle", not_yet(3)));
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(CHECK)).await;

    j.step("a stack is checked together, up to the one that squashing would break");
    let mut ids = Vec::new();
    for branch in ["lower", "middle", "upper"] {
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
        ids.push(id);
    }
    open_pr(&gh.state, "lower", ready(1));
    open_pr(&gh.state, "middle", stacked("lower", ready(2)));
    open_pr(&gh.state, "upper", stacked("middle", ready(3)));
    nudge(&c, &ids[2]).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "the group ends before it, and it waits next with no fault of its own",
        line["groups"][0]["workstreamIds"] == json!(ids[..2])
            && kind(&line, "upper") == "waiting"
            && entry(&line, "upper")["state"]["place"] == json!(3),
        json!({ "group": line["groups"][0]["workstreamIds"], "upper": entry(&line, "upper")["state"] }),
    );

    j.step("the two below merge onto the target, base first");
    approve(&c, &project, &token(&line)).await.expect("approve");
    let line = until(&c, &project, |line| kind(line, "upper") == "conflict").await;
    let upper = entry(&line, "upper");
    j.guard(
        "each goes into main, and the last keeps its place while its branch is brought up to date",
        fake_gh::merges(&gh.state) == ["#1 --squash main", "#2 --squash main"]
            && titles(&line, "inLine") == ["upper"]
            && upper["state"]["with"]["title"] == json!("middle")
            && upper["state"]["files"] == json!(["shared"]),
        json!({ "merges": fake_gh::merges(&gh.state), "inLine": titles(&line, "inLine"), "with": upper["state"]["with"]["title"] }),
    );

    j.step("with main merged in and its own side kept, it goes on from its place");
    let git = |args: &[&str]| sandbox.git(&gh.repo, args);
    git(&["fetch", "--quiet", "--refmap=", "origin", "main"]);
    git(&["checkout", "--quiet", "--detach", "upper"]);
    git(&["merge", "--quiet", "--no-edit", "-X", "ours", "FETCH_HEAD"]);
    git(&["push", "--quiet", "origin", "HEAD:refs/heads/upper"]);
    git(&["checkout", "--quiet", "main"]);
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    approve(&c, &project, &token(&line)).await.expect("approve");
    until(&c, &project, |line| kind(line, "upper") == "merged").await;
    let shared = sandbox.git(&gh.bare, &["show", "main:shared"]);
    j.guard(
        "it merges last, with its own text",
        fake_gh::merges(&gh.state).last().map(String::as_str) == Some("#3 --squash main")
            && shared == "upper",
        json!({ "merges": fake_gh::merges(&gh.state), "shared": shared }),
    );

    j.step("a stacked conflict after another change on main warns the agent to keep main's other changes");
    gh.push(&sandbox, "price1", "main", &[("price", "110\n")]);
    gh.push(&sandbox, "price2", "price1", &[("price", "120\n")]);
    open_pr(&gh.state, "price1", ready(4));
    open_pr(&gh.state, "price2", stacked("price1", not_yet(5)));
    let ws_p1 = workstream(&mut j, &c, &project, "price1").await;
    let ws_p2 = workstream(&mut j, &c, &project, "price2").await;
    let p2_agent = start_agent(&c, &ws_p2).await;
    j.alias(&p2_agent, "$P2_AGENT");
    join(&mut j, &c, &ws_p1, MergePlace::Back).await;
    join(&mut j, &c, &ws_p2, MergePlace::Back).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    approve(&c, &project, &token(&line))
        .await
        .expect("approve price1");
    until(&c, &project, |line| kind(line, "price1") == "merged").await;
    git(&["fetch", "--quiet", "--refmap=", "origin", "main"]);
    git(&["checkout", "--quiet", "-B", "main", "FETCH_HEAD"]);
    std::fs::write(gh.repo.join("price"), "999\n").expect("colleague updates price on main");
    git(&["add", "price"]);
    git(&["commit", "--quiet", "-m", "colleague sets price to 999"]);
    git(&["push", "--quiet", "origin", "main"]);
    open_pr(&gh.state, "price2", stacked("price1", ready(5)));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| kind(line, "price2") == "conflict").await;
    let read_note = || {
        goal_stub::stdin(&sandbox, &p2_agent)
            .into_iter()
            .filter_map(|v| {
                v.pointer("/message/content")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| Some(v.to_string()))
            })
            .find(|text| text.contains("[from hyprlayer]"))
    };
    let heard = eventually(IO, || read_note().is_some()).await;
    let prompt = read_note().unwrap_or_default();
    let names_below = prompt.contains("pull request #4 \"E2E #4\"");
    let mentions_landed = prompt.contains("already landed on main");
    let scopes_own_side =
        prompt.contains("For lines that came from") && prompt.contains("keep this branch's side");
    let keeps_other_changes = prompt.contains("keep every other change main has")
        && prompt.contains("check the result before pushing");
    let no_blanket_ours =
        !prompt.contains("own side of each conflict") && !prompt.contains("side of each conflict");
    j.guard(
        "agent note names the landed PR below, limits keeping this branch's side to its lines, and preserves main's other changes",
        heard
            && kind(&line, "price2") == "conflict"
            && names_below
            && mentions_landed
            && scopes_own_side
            && keeps_other_changes
            && no_blanket_ours,
        json!({
            "heard": heard,
            "namesBelow": names_below,
            "mentionsLanded": mentions_landed,
            "scopesOwnSide": scopes_own_side,
            "keepsOtherChanges": keeps_other_changes,
            "noBlanketOurs": no_blanket_ours,
        }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_crash() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_crash", &sandbox);
    for (at, branch) in ["one", "two"].into_iter().enumerate() {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        open_pr(&gh.state, branch, not_yet(at as u32 + 1));
    }
    let mut server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(CHECK)).await;
    let one = workstream(&mut j, &c, &project, "one").await;
    let two = workstream(&mut j, &c, &project, "two").await;
    join(&mut j, &c, &one, MergePlace::Back).await;
    join(&mut j, &c, &two, MergePlace::Back).await;
    open_pr(&gh.state, "one", ready(1));
    open_pr(&gh.state, "two", ready(2));
    nudge(&c, &two).await;

    j.step("the server dies after GitHub merged and before it could save that");
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    std::fs::write(gh.state.join(fake_gh::HANG_AFTER), "1").expect("hold gh after the merge");
    approve(&c, &project, &token(&line)).await.expect("approve");
    let merged = eventually(MERGES, || fake_gh::merges(&gh.state).len() == 1).await;
    let before = c
        .list_merge_lines(project.clone())
        .await
        .expect("list_merge_lines");
    let before = kind(&json!(before[0]), "one");
    let died = server.kill().await;
    j.guard(
        "the line still said merging when it died",
        merged && died && before == "merging",
        json!({ "merged": merged, "died": died, "before": before }),
    );

    j.step("another server holding the line keeps this one out");
    let lock = std::fs::read_dir(gh.repo.join(".git"))
        .expect("read the git dir")
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| {
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            name.starts_with("hyprlayer-merge-line-") && name.ends_with(".lock")
        })
        .expect("the line's lock file");
    let held = std::fs::File::options()
        .write(true)
        .open(lock)
        .expect("open the lock");
    held.lock().expect("take the lock");
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let line = until(&c, &project, |line| {
        line["state"]["hold"] == json!("other_server")
    })
    .await;
    j.guard(
        "it says who it waits for and asks GitHub for nothing",
        line["state"]["hold"] == json!("other_server") && fake_gh::merges(&gh.state).len() == 1,
        json!({ "state": line["state"]["hold"] }),
    );
    drop(held);
    look_again(&c, &project).await;

    j.step("the next server reads what happened and goes on");
    let line = until(&c, &project, |line| {
        kind(line, "two") == "merged" || !token(line).is_empty()
    })
    .await;
    if !token(&line).is_empty() {
        approve(&c, &project, &token(&line)).await.expect("approve");
    }
    let line = until(&c, &project, |line| kind(line, "two") == "merged").await;
    let log = std::fs::read_to_string(gh.state.join("calls.log")).expect("read the gh calls");
    let asked = log.lines().filter(|l| l.starts_with("pr merge 1 ")).count();
    j.guard(
        "the first isn't asked for again, and the second merges after it",
        asked == 1
            && kind(&line, "one") == "merged"
            && fake_gh::merges(&gh.state) == ["#1 --squash main", "#2 --squash main"],
        json!({ "asked": asked, "merges": fake_gh::merges(&gh.state) }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_target_moves() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_target_moves", &sandbox);
    for (at, branch) in ["one", "two", "three"].into_iter().enumerate() {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        open_pr(&gh.state, branch, not_yet(at as u32 + 1));
    }
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(CHECK)).await;
    let mut ids = Vec::new();
    for branch in ["one", "two", "three"] {
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
        ids.push(id);
    }

    j.step("somebody pushes to main at the last moment, and nothing is broken");
    open_pr(&gh.state, "one", ready(1));
    open_pr(&gh.state, "two", ready(2));
    nudge(&c, &ids[2]).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let first = token(&line);
    let good = gh.aside(&sandbox, &[("aside", "work\n")]);
    std::fs::write(gh.state.join(fake_gh::PUSH_FIRST), good).expect("push before the merge");
    approve(&c, &project, &first).await.expect("approve");
    let line = until(&c, &project, |line| {
        !token(line).is_empty() && token(line) != first
    })
    .await;
    j.guard(
        "the target is checked as it is, and the line goes on by itself to the next group",
        fake_gh::merges(&gh.state) == ["#1 --squash main"]
            && line["state"]["kind"] == json!("running")
            && kind(&line, "two") == "needs_ok"
            && gh.checks() == 3,
        json!({ "merges": fake_gh::merges(&gh.state), "state": line["state"], "checks": gh.checks() }),
    );

    j.step("the push at the last moment breaks main");
    let bad = gh.aside(&sandbox, &[("bad", "")]);
    std::fs::write(gh.state.join(fake_gh::PUSH_FIRST), bad).expect("push before the merge");
    open_pr(&gh.state, "three", ready(3));
    approve(&c, &project, &token(&line)).await.expect("approve");
    let line = until(&c, &project, |line| {
        line["state"]["kind"] == json!("stopped")
    })
    .await;
    j.guard(
        "the line stops with the end of the output, and merges nothing more",
        line["state"]["stop"] == json!("target_fails")
            && text(&line, "/state/detail").contains("BAD FILE")
            && titles(&line, "inLine") == ["three"]
            && fake_gh::merges(&gh.state).len() == 2,
        json!({ "stop": line["state"]["stop"], "detail": line["state"]["detail"], "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("once main is fixed, starting the line again checks it first");
    sandbox.git(
        &gh.repo,
        &["fetch", "--quiet", "--refmap=", "origin", "main"],
    );
    sandbox.git(&gh.repo, &["checkout", "--quiet", "--detach", "FETCH_HEAD"]);
    sandbox.git(&gh.repo, &["rm", "--quiet", "bad"]);
    sandbox.git(&gh.repo, &["commit", "--quiet", "--message", "Fix main"]);
    sandbox.git(
        &gh.repo,
        &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
    );
    sandbox.git(&gh.repo, &["checkout", "--quiet", "main"]);
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    approve(&c, &project, &token(&line)).await.expect("approve");
    let line = until(&c, &project, |line| kind(line, "three") == "merged").await;
    j.guard(
        "the last one merges",
        kind(&line, "three") == "merged" && fake_gh::merges(&gh.state).len() == 3,
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );
    server.shutdown(&c).await;
    j.finish();
}

async fn start_agent(c: &RpcClient, ws: &str) -> String {
    let (session, _, _, mut events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_START".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    c.launch_and_converse(session.id.clone())
        .await
        .expect("launch_and_converse");
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return;
            }
        }
    })
    .await;
    session.id
}

fn told(sandbox: &Sandbox, session: &str) -> usize {
    goal_stub::stdin(sandbox, session)
        .iter()
        .filter(|line| line.to_string().contains("went out of the merge queue"))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_lead_limits() {
    let mut sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "lifecycle", "");
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_lead_limits", &sandbox);
    for branch in [
        "own", "pushed", "authored", "later", "bad", "next", "last", "queued",
    ] {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
    }
    open_pr(&gh.state, "own", ready(1));
    open_pr(&gh.state, "pushed", ready(2));
    let tip = gh.tip(&sandbox, "pushed");
    fake_gh::set_pushes(&gh.state, "pushed", &[("stranger", &tip), ("e2e", "0000")]);
    let authored = FakePr {
        author: "stranger",
        ..ready(3)
    };
    open_pr(&gh.state, "authored", authored);
    open_pr(&gh.state, "later", not_yet(4));
    open_pr(&gh.state, "bad", ready(5));
    open_pr(&gh.state, "next", ready(6));
    open_pr(&gh.state, "last", ready(7));
    open_pr(&gh.state, "queued", not_yet(8));
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(CHECK)).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    update_settings(&mut j, &c, |s| {
        let mut lead = s.agent_control.lead();
        lead.permission_mode = LeadPermissionMode(Some(PermissionMode::BypassPermissions));
        s.agent_control.lead = Some(lead);
    })
    .await;
    let mut ids = Vec::new();
    for branch in [
        "own", "pushed", "authored", "later", "bad", "next", "last", "queued",
    ] {
        ids.push(workstream(&mut j, &c, &project, branch).await);
    }
    let agent = start_agent(&c, &ids[4]).await;
    j.alias(&agent, "$AGENT");
    let lead = message_lead(&mut j, &c, &project).await;
    j.alias(&lead, "$LEAD");
    let mut mcp = lead_mcp(&mut j, &sandbox, &lead, "$LEAD_TOKEN", "").await;

    j.step("a Lead puts in line only what the user wrote");
    let mut refusals = Vec::new();
    for id in &ids[1..3] {
        let said = mcp
            .call("merge_line_join", json!({ "workstream_id": id }))
            .await;
        let first = tool_text(&said)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        refusals.push(json!({ "failed": tool_failed(&said), "said": first }));
    }
    let empty = lines(&mut j, &c, &project).await;
    j.guard(
        "one with a stranger's push and one a stranger opened are both refused",
        refusals
            .iter()
            .all(|r| r["failed"] == json!(true) && text(r, "/said").starts_with("merge_user_only"))
            && empty == json!([]),
        json!({ "refusals": refusals }),
    );
    let own = mcp
        .call("merge_line_join", json!({ "workstream_id": ids[0] }))
        .await;
    let line = until(&c, &project, |line| kind(line, "own") == "merged").await;
    j.guard(
        "the user's own goes in line, and in bypass it merges without an OK",
        !tool_failed(&own)
            && kind(&line, "own") == "merged"
            && fake_gh::merges(&gh.state) == ["#1 --squash main"],
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("the OK, the user's own Resume, the method and the check stay the user's");
    let as_lead = server.connect().await;
    as_lead
        .announce_agent(agent_token(&sandbox, &lead))
        .await
        .expect("announce_agent");
    let main = "main".to_string();
    let codes = [
        as_lead
            .approve_merge_group(project.clone(), main.clone(), MergeApproval("any".into()))
            .await
            .map(|_| ()),
        as_lead
            .resume_merge_line(project.clone(), main, None)
            .await
            .map(|_| ()),
        as_lead
            .set_merge_method(project.clone(), MergeMethod::Rebase)
            .await
            .map(|_| ()),
        as_lead
            .set_scripts(project.clone(), ScriptSettings::default())
            .await
            .map(|_| ()),
    ]
    .map(|said| said.map_or_else(|e| e.code, |()| "ok".into()));
    let as_agent = server.connect().await;
    as_agent
        .announce_agent(agent_token(&sandbox, &agent))
        .await
        .expect("announce_agent");
    let other = as_agent
        .join_merge_line(ids[0].clone(), MergePlace::Back, None)
        .await
        .map_or_else(|e| e.code, |_| "ok".into());
    j.guard(
        "the Lead is refused each of them, and an agent that isn't the Lead can't join",
        codes.iter().all(|code| code == "agent_control_denied") && other == "agent_control_denied",
        json!({ "lead": codes, "agent": other }),
    );

    j.step("a stranger's commit on a waiting entry needs the OK, in bypass too");
    let joined = mcp
        .call("merge_line_join", json!({ "workstream_id": ids[3] }))
        .await;
    let old = gh.tip(&sandbox, "later");
    gh.push(&sandbox, "later", "main", &[("later", "changed\n")]);
    let tip = gh.tip(&sandbox, "later");
    fake_gh::set_pushes(&gh.state, "later", &[("stranger", &tip), ("e2e", &old)]);
    open_pr(&gh.state, "later", ready(4));
    nudge(&c, &ids[3]).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let waits = fake_gh::merges(&gh.state).len() == 1 && kind(&line, "later") == "needs_ok";
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| kind(line, "later") == "merged").await;
    j.guard(
        "it waits for the user, and merges once they said OK",
        !tool_failed(&joined) && waits && kind(&line, "later") == "merged",
        json!({ "waits": waits, "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("one that fails is handed to its own agent, once for each commit");
    gh.push(&sandbox, "bad", "main", &[("bad", "")]);
    mcp.call("merge_line_join", json!({ "workstream_id": ids[4] }))
        .await;
    let line = until(&c, &project, |line| kind(line, "bad") == "failed").await;
    let heard = eventually(IO, || told(&sandbox, &agent) == 1).await;
    let on_it = until(&c, &project, |line| {
        entry(line, "bad")["agentFixingSince"].is_f64()
    })
    .await;
    let sessions = c
        .list_sessions(ids[4].clone())
        .await
        .expect("list_sessions");
    mcp.call("merge_line_join", json!({ "workstream_id": ids[4] }))
        .await;
    until(&c, &project, |line| kind(line, "bad") == "waiting").await;
    until(&c, &project, |line| kind(line, "bad") == "failed").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    j.guard(
        "its agent hears why, the entry says so, no new agent starts, and the same commit isn't told twice",
        kind(&line, "bad") == "failed"
            && heard
            && entry(&on_it, "bad")["agentFixingSince"].is_f64()
            && sessions.len() == 1
            && told(&sandbox, &agent) == 1,
        json!({ "heard": heard, "sessions": sessions.len(), "told": told(&sandbox, &agent) }),
    );

    j.step("main breaks and the line stops: who may start it again");
    gh.aside(&sandbox, &[("bad", "")]);
    sandbox.git(&gh.bare, &["push", "--quiet", ".", "aside:main"]);
    mcp.call("merge_line_join", json!({ "workstream_id": ids[5] }))
        .await;
    until(&c, &project, stopped).await;
    let seen = parsed(&mcp.call("merge_line", json!({})).await);
    j.guard(
        "the Lead reads why it stopped",
        seen[0]["state"]["stop"] == json!("target_fails")
            && text(&seen, "/0/state/detail").contains("BAD FILE"),
        json!({ "stop": seen[0]["state"]["stop"], "detail": seen[0]["state"]["detail"] }),
    );
    let swapped = match cfg!(windows) {
        true => "Add-Content \"$env:HL_PROJECT_PATH/../swapped.log\" run",
        false => "echo run >> \"$HL_PROJECT_PATH/../swapped.log\"",
    };
    let checks = gh.checks();
    let resume_main = json!({ "target": "main" });
    let refusal = |said: &Value| match tool_failed(said) {
        true => tool_text(said)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string(),
        false => "ok".to_string(),
    };
    let mode = async |mode| {
        c.set_session_permission_mode(lead.clone(), Some(mode))
            .await
            .expect("set_session_permission_mode")
    };
    mode(PermissionMode::Auto).await;
    let in_auto = refusal(&mcp.call("merge_line_resume", resume_main.clone()).await);
    mode(PermissionMode::BypassPermissions).await;
    let elsewhere = import(&mut j, &c, &sandbox, "elsewhere").await;
    let their_lead = message_lead(&mut j, &c, &elsewhere).await;
    j.alias(&their_lead, "$THEIR_LEAD");
    drop(lead_mcp(&mut j, &sandbox, &their_lead, "$THEIR_TOKEN", "").await);
    let as_their_lead = server.connect().await;
    as_their_lead
        .announce_agent(agent_token(&sandbox, &their_lead))
        .await
        .expect("announce_agent");
    let asked = async |who: &RpcClient| {
        who.resume_merge_line_for_lead(project.clone(), "main".into())
            .await
            .map_or_else(|e| format!("{}: {}", e.code, e.message), |_| "ok".into())
    };
    let by_agent = asked(&as_agent).await;
    let by_their_lead = asked(&as_their_lead).await;
    let by_user = asked(&c).await;
    gh.settings(Some(swapped), &[]);
    let swapped_since = refusal(&mcp.call("merge_line_resume", resume_main.clone()).await);
    gh.settings(Some(CHECK), &[]);
    let still = until(&c, &project, stopped).await;
    j.guard(
        "a Lead in auto, another agent, another project's Lead and a check that changed since are each refused, and nothing runs",
        in_auto.contains("only in bypass mode")
            && by_agent.contains("only a project's Lead")
            && by_their_lead.contains("another project")
            && by_user.starts_with("agent_control_denied")
            && swapped_since.contains("only the user approves")
            && still["state"]["stop"] == json!("target_fails")
            && gh.checks() == checks
            && !gh.beside("swapped.log").exists(),
        json!({ "auto": in_auto, "agent": by_agent, "theirLead": by_their_lead, "user": by_user, "changed": swapped_since, "stop": still["state"]["stop"] }),
    );
    sandbox.git(
        &gh.repo,
        &["fetch", "--quiet", "--refmap=", "origin", "main"],
    );
    sandbox.git(&gh.repo, &["checkout", "--quiet", "--detach", "FETCH_HEAD"]);
    sandbox.git(&gh.repo, &["rm", "--quiet", "bad"]);
    sandbox.git(&gh.repo, &["commit", "--quiet", "--message", "Fix main"]);
    sandbox.git(
        &gh.repo,
        &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
    );
    sandbox.git(&gh.repo, &["checkout", "--quiet", "main"]);
    let started = refusal(&mcp.call("merge_line_resume", resume_main.clone()).await);
    let line = until(&c, &project, |line| kind(line, "next") == "merged").await;
    let logged = sandbox
        .server_log()
        .contains("merge line main: the project's Lead started it again after target_fails");
    j.guard(
        "with main fixed, the Lead in bypass starts it again, the log says so, and the line goes on",
        started == "ok" && kind(&line, "next") == "merged" && logged,
        json!({ "started": started, "next": kind(&line, "next"), "logged": logged }),
    );

    j.step("the check changes, and the Lead can't start the line with it");
    gh.settings(Some(swapped), &[]);
    mcp.call("merge_line_join", json!({ "workstream_id": ids[6] }))
        .await;
    let shown = until(&c, &project, stopped).await;
    let refused = refusal(&mcp.call("merge_line_resume", resume_main.clone()).await);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let after = until(&c, &project, |_| true).await;
    j.guard(
        "it is refused, the line shows the same command and approval, and nothing ran or merged",
        shown["state"]["stop"] == json!("check_changed")
            && refused.contains("only the user approves")
            && after["state"] == shown["state"]
            && kind(&after, "last") == "waiting"
            && !gh.beside("swapped.log").exists(),
        json!({ "stop": shown["state"]["stop"], "refused": refused, "last": kind(&after, "last") }),
    );
    let _ = resume(&c, &project, &shown).await;
    let line = until(&c, &project, |line| kind(line, "last") == "merged").await;
    j.guard(
        "the user's Resume still approves it, and only then it runs",
        kind(&line, "last") == "merged" && gh.beside("swapped.log").exists(),
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("main gets GitHub's own queue");
    mcp.call("merge_line_join", json!({ "workstream_id": ids[7] }))
        .await;
    let queued = FakePr {
        github_queue: true,
        ..ready(8)
    };
    open_pr(&gh.state, "queued", queued);
    nudge(&c, &ids[7]).await;
    let line = until(&c, &project, stopped).await;
    let refused = refusal(&mcp.call("merge_line_resume", resume_main).await);
    open_pr(&gh.state, "queued", ready(8));
    nudge(&c, &ids[7]).await;
    let after = until(&c, &project, |line| kind(line, "queued") == "merged").await;
    j.guard(
        "the Lead is refused, and the line goes on by itself once the queue is off",
        line["state"]["stop"] == json!("github_queue")
            && refused.contains("GitHub's own merge queue")
            && kind(&after, "queued") == "merged",
        json!({ "stop": line["state"]["stop"], "refused": refused, "then": kind(&after, "queued") }),
    );
    drop(mcp);
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_blocked() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_blocked", &sandbox);
    gh.push(&sandbox, "one", "main", &[("one", "work\n")]);
    let unreviewed = FakePr {
        merge_state: "BLOCKED",
        review_decision: "REVIEW_REQUIRED",
        ..FakePr::new(1, "OPEN")
    };
    open_pr(&gh.state, "one", unreviewed);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    let one = workstream(&mut j, &c, &project, "one").await;
    join(&mut j, &c, &one, MergePlace::Back).await;

    j.step("one that needs a review steps out, and comes back once it has it");
    let line = until(&c, &project, |line| kind(line, "one") == "blocked").await;
    let block = entry(&line, "one")["state"]["block"].clone();
    open_pr(&gh.state, "one", ready(1));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "nobody had to put it back in line",
        block == json!("needs_review") && kind(&line, "one") == "needs_ok",
        json!({ "block": block, "then": kind(&line, "one") }),
    );

    j.step("without a check command, a failing check holds it too");
    open_pr(
        &gh.state,
        "one",
        with_checks(1, vec![ran("lint", "FAILURE", 1)]),
    );
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| kind(line, "one") == "blocked").await;
    let named = entry(&line, "one")["state"]["detail"].clone();
    open_pr(&gh.state, "one", with_checks(1, vec![running("lint", 2)]));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| kind(line, "one") == "waiting").await;
    let pending = entry(&line, "one")["githubChecksPending"].clone();
    open_pr(
        &gh.state,
        "one",
        with_checks(1, vec![ran("lint", "SUCCESS", 2)]),
    );
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "it is named, waits while the check runs again, and goes on after",
        named == json!("lint") && pending == json!(true) && kind(&line, "one") == "needs_ok",
        json!({ "named": named, "pending": pending, "then": kind(&line, "one") }),
    );

    j.step("GitHub refuses the merge for a reason of its own");
    std::fs::write(gh.state.join(fake_gh::REFUSE), "a rule says no").expect("refuse merges");
    approve(&c, &project, &token(&line)).await.expect("approve");
    let line = until(&c, &project, |line| kind(line, "one") == "blocked").await;
    let state = entry(&line, "one")["state"].clone();
    std::fs::remove_file(gh.state.join(fake_gh::REFUSE)).expect("allow merges");
    let unstable = FakePr {
        merge_state: "UNSTABLE",
        ..ready(1)
    };
    open_pr(&gh.state, "one", unstable);
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "the entry says what GitHub said, and comes back when its state there changes",
        state["block"] == json!("refused")
            && text(&state, "/detail").contains("a rule says no")
            && kind(&line, "one") == "needs_ok",
        json!({ "block": state["block"], "detail": state["detail"] }),
    );

    j.step("the connection drops after GitHub took the request");
    std::fs::write(gh.state.join(fake_gh::DROP_AFTER), "1").expect("drop the answer");
    approve(&c, &project, &token(&line)).await.expect("approve");
    let line = until(&c, &project, |line| kind(line, "one") == "merged").await;
    let log = std::fs::read_to_string(gh.state.join("calls.log")).expect("read the gh calls");
    let asked = log.lines().filter(|l| l.starts_with("pr merge 1 ")).count();
    j.guard(
        "the line waits, reads that it merged, and doesn't ask again",
        kind(&line, "one") == "merged" && asked == 2 && fake_gh::merges(&gh.state).len() == 1,
        json!({ "asked": asked, "merges": fake_gh::merges(&gh.state) }),
    );

    j.step("with a check command set, a failing GitHub check that isn't required holds its pull request");
    set_check(&mut j, &c, &project, Some(CHECK)).await;
    let on = |base: &'static str, pr: FakePr| FakePr { base, ..pr };
    let green = || {
        vec![
            ran("lint", "FAILURE", 1),
            ran("lint", "SUCCESS", 2),
            ran("deploy", "CANCELLED", 1),
            ran("deploy", "SUCCESS", 2),
            ran("docs", "SKIPPED", 1),
            ran("size", "NEUTRAL", 1),
        ]
    };
    gh.push(&sandbox, "red", "main", &[("red", "work\n")]);
    gh.push(&sandbox, "above", "red", &[("above", "work\n")]);
    gh.push(&sandbox, "top", "above", &[("top", "work\n")]);
    gh.push(&sandbox, "apart", "main", &[("apart", "work\n")]);
    gh.push(&sandbox, "later", "main", &[("later", "work\n")]);
    let failing = vec![
        ran("unit", "SUCCESS", 1),
        ran("lint", "SUCCESS", 1),
        ran("lint", "FAILURE", 2),
    ];
    open_pr(&gh.state, "red", with_checks(2, failing));
    open_pr(&gh.state, "above", on("red", with_checks(3, green())));
    open_pr(&gh.state, "top", on("above", with_checks(8, green())));
    open_pr(&gh.state, "apart", not_yet(4));
    open_pr(&gh.state, "later", not_yet(5));
    let queue = ["red", "above", "top", "apart", "later"];
    let mut ids = Vec::new();
    for branch in queue {
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
        ids.push(id);
    }
    until(&c, &project, |line| kind(line, "red") == "blocked").await;
    open_pr(&gh.state, "apart", with_checks(4, green()));
    open_pr(&gh.state, "later", with_checks(5, green()));
    nudge(&c, &ids[4]).await;
    let both = |line: &Value| {
        !token(line).is_empty() && line["groups"][0]["workstreamIds"] == json!(ids[3..])
    };
    let line = until(&c, &project, both).await;
    let held = entry(&line, "red")["state"].clone();
    let places = ["above", "top"].map(|b| entry(&line, b)["state"]["place"].clone());
    j.guard(
        "it keeps its place and names the check, the one stacked on it waits, and the others pass them",
        held["block"] == json!("checks_failing")
            && held["detail"] == json!("lint")
            && titles(&line, "inLine") == queue
            && kind(&line, "above") == "waiting"
            && kind(&line, "top") == "waiting"
            && places == [json!(1), json!(2)]
            && both(&line)
            && fake_gh::merges(&gh.state).len() == 1,
        json!({ "block": held["block"], "detail": held["detail"], "inLine": titles(&line, "inLine"),
            "above": kind(&line, "above"), "places": places, "group": line["groups"][0]["workstreamIds"] }),
    );

    j.step("checks turn red after the group was tested, one of them only cancelled");
    let old = token(&line);
    let red = vec![
        ran("deploy", "SUCCESS", 1),
        ran("deploy", "CANCELLED", 2),
        ran("lint", "FAILURE", 1),
    ];
    open_pr(
        &gh.state,
        "apart",
        with_checks(4, vec![ran("deploy", "CANCELLED", 1)]),
    );
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        kind(line, "apart") == "blocked" && !token(line).is_empty()
    })
    .await;
    let one = entry(&line, "apart")["state"].clone();
    let alone = line["groups"][0]["workstreamIds"].clone();
    open_pr(&gh.state, "later", with_checks(5, red));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| kind(line, "later") == "blocked").await;
    let stale = approve(&c, &project, &old).await;
    let two = entry(&line, "later")["state"].clone();
    j.guard(
        "the group goes on without the red one, both names are given, and the old OK merges nothing",
        one["detail"] == json!("deploy")
            && alone == json!([ids[4]])
            && two["detail"] == json!("deploy\nlint")
            && titles(&line, "inLine") == queue
            && stale == Err("merge_approval_outdated".into())
            && fake_gh::merges(&gh.state).len() == 1,
        json!({ "cancelled": one["detail"], "group": alone, "two": two["detail"],
            "inLine": titles(&line, "inLine"), "stale": stale.err() }),
    );
    let reads = || gh.asked("api graphql").len();
    let before = reads();
    tokio::time::sleep(Duration::from_secs(10)).await;
    let quiet = reads() - before;
    j.guard(
        "a queue of held ones doesn't look again until its next minute",
        quiet <= 2 * queue.len(),
        json!({ "quiet": quiet <= 2 * queue.len() }),
    );

    j.step("the failed checks run again, and one pull request gets a new push");
    let again = |name: &str| vec![ran(name, "FAILURE", 2), running(name, 3)];
    let waits = |line: &Value, title: &str| {
        kind(line, title) == "waiting" && entry(line, title)["githubChecksPending"] == json!(true)
    };
    gh.push(&sandbox, "later", "main", &[("later", "fixed\n")]);
    open_pr(&gh.state, "later", with_checks(5, Vec::new()));
    open_pr(&gh.state, "apart", with_checks(4, again("deploy")));
    open_pr(&gh.state, "red", with_checks(2, again("lint")));
    look_again(&c, &project).await;
    let held = ["red", "apart", "later"];
    let first = until(&c, &project, |line| held.iter().all(|b| waits(line, b))).await;
    open_pr(
        &gh.state,
        "later",
        with_checks(5, vec![running("deploy", 3)]),
    );
    nudge(&c, &ids[4]).await;
    look_again(&c, &project).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let line = until(&c, &project, |_| true).await;
    j.guard(
        "each waits for its checks from its place, also before the new commit has any",
        held.iter().all(|b| waits(&first, b) && waits(&line, b))
            && titles(&line, "inLine") == queue
            && line["groups"] == json!([]),
        json!({ "first": held.map(|b| waits(&first, b)), "then": held.map(|b| waits(&line, b)),
            "inLine": titles(&line, "inLine"), "groups": line["groups"].as_array().map(Vec::len) }),
    );

    j.step("one check fails again before a restart, and another never ends");
    open_pr(
        &gh.state,
        "red",
        with_checks(2, vec![ran("lint", "FAILURE", 4)]),
    );
    look_again(&c, &project).await;
    until(&c, &project, |line| kind(line, "red") == "blocked").await;
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    announce(&mut j, &c).await;
    c.set_env_overlay(std::collections::BTreeMap::new())
        .await
        .expect("set_env_overlay");
    open_pr(&gh.state, "later", with_checks(5, green()));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        kind(line, "red") == "blocked" && !token(line).is_empty()
    })
    .await;
    j.guard(
        "both are still held after it, each in its place, and only the one with no check left goes on",
        titles(&line, "inLine") == queue
            && entry(&line, "red")["state"]["detail"] == json!("lint")
            && waits(&line, "apart")
            && line["groups"][0]["workstreamIds"] == json!([ids[4]])
            && fake_gh::merges(&gh.state).len() == 1,
        json!({ "red": entry(&line, "red")["state"]["detail"], "apart": waits(&line, "apart"),
            "group": line["groups"][0]["workstreamIds"] }),
    );

    j.step("a check fails in the middle of a stack");
    gh.push(&sandbox, "later", "main", &[("later", "again\n")]);
    open_pr(&gh.state, "red", with_checks(2, green()));
    open_pr(
        &gh.state,
        "above",
        on("red", with_checks(3, vec![ran("lint", "FAILURE", 4)])),
    );
    look_again(&c, &project).await;
    let below = json!([ids[0], ids[4]]);
    let line = until(&c, &project, |line| {
        !token(line).is_empty() && line["groups"][0]["workstreamIds"] == below
    })
    .await;
    j.guard(
        "the one below goes on, and the one above waits",
        line["groups"][0]["workstreamIds"] == below
            && kind(&line, "above") == "blocked"
            && kind(&line, "top") == "waiting"
            && titles(&line, "inLine") == queue,
        json!({ "group": line["groups"][0]["workstreamIds"], "above": kind(&line, "above"),
            "top": kind(&line, "top"), "inLine": titles(&line, "inLine") }),
    );

    j.step("the checks pass, beside older failed and cancelled runs and skipped and neutral ones");
    gh.push(&sandbox, "later", "main", &[("later", "last\n")]);
    open_pr(&gh.state, "above", on("red", with_checks(3, green())));
    open_pr(&gh.state, "apart", with_checks(4, green()));
    open_pr(&gh.state, "later", with_checks(5, green()));
    look_again(&c, &project).await;
    let all = |line: &Value| line["groups"][0]["workstreamIds"] == json!(ids);
    let line = until(&c, &project, |line| !token(line).is_empty() && all(line)).await;
    let back = titles(&line, "inLine");
    approve(&c, &project, &token(&line)).await.expect("approve");
    until(&c, &project, |line| {
        queue.iter().all(|b| kind(line, b) == "merged")
    })
    .await;
    let merges = fake_gh::merges(&gh.state);
    j.guard(
        "they go on by themselves, from the places they had",
        back == queue
            && merges[1..]
                == [
                    "#2 --squash main",
                    "#3 --squash main",
                    "#8 --squash main",
                    "#4 --squash main",
                    "#5 --squash main",
                ],
        json!({ "inLine": back, "merges": merges }),
    );

    j.step("a check past the first hundred fails, and one app's failure has another app's newer namesake");
    let paged = |gh: &Github| {
        gh.asked("api graphql")
            .iter()
            .filter(|call| call.contains(" after="))
            .count()
    };
    let extra = paged(&gh);
    let hundred_and = |last: Value| {
        let checks = (0..100).map(|n| ran(&format!("shard {n}"), "SUCCESS", 1));
        with_checks(6, checks.chain([last]).collect())
    };
    let by_app = |app: &str, check: Value| {
        let mut check = check;
        check["checkSuite"] = json!({ "app": { "slug": app }, "workflowRun": null });
        check
    };
    for branch in ["many", "twins"] {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
    }
    open_pr(&gh.state, "many", not_yet(6));
    let twins = |first: &str| {
        let checks = [("one-ci", first, 1), ("two-ci", "SUCCESS", 2)];
        let checks = checks.map(|(app, end, at)| by_app(app, ran("build", end, at)));
        with_checks(7, checks.to_vec())
    };
    open_pr(&gh.state, "twins", twins("FAILURE"));
    for branch in ["many", "twins"] {
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
    }
    let twin = until(&c, &project, |line| {
        kind(line, "twins") == "blocked" || !token(line).is_empty()
    })
    .await;
    let mut unread = Vec::new();
    for trouble in [fake_gh::FAIL_PAGE, fake_gh::LOSE_PAGE] {
        std::fs::write(gh.state.join(trouble), "").expect("break the second page");
        open_pr(&gh.state, "many", hundred_and(ran("last", "FAILURE", 1)));
        look_again(&c, &project).await;
        let line = until(&c, &project, |line| {
            line["state"]["kind"] == json!("held") || !token(line).is_empty()
        })
        .await;
        unread.push(json!([line["state"]["kind"], line["groups"]]));
        std::fs::remove_file(gh.state.join(trouble)).expect("mend the second page");
        open_pr(&gh.state, "many", not_yet(6));
        look_again(&c, &project).await;
        until(&c, &project, |line| {
            line["state"]["kind"] == json!("running")
        })
        .await;
    }
    open_pr(&gh.state, "many", hundred_and(ran("last", "FAILURE", 1)));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        kind(line, "many") == "blocked" || !token(line).is_empty()
    })
    .await;
    j.guard(
        "both are held by name, and nothing is tested while a page can't be read",
        entry(&twin, "twins")["state"]["detail"] == json!("build")
            && entry(&line, "many")["state"]["detail"] == json!("last")
            && unread == [json!(["held", []]), json!(["held", []])]
            && fake_gh::merges(&gh.state).len() == 6,
        json!({ "twins": entry(&twin, "twins")["state"]["detail"],
            "many": entry(&line, "many")["state"]["detail"], "unread": unread }),
    );
    open_pr(&gh.state, "many", hundred_and(ran("last", "SUCCESS", 1)));
    open_pr(&gh.state, "twins", twins("SUCCESS"));
    look_again(&c, &project).await;
    let both =
        |line: &Value| line["groups"][0]["workstreamIds"].as_array().map(Vec::len) == Some(2);
    let line = until(&c, &project, |line| !token(line).is_empty() && both(line)).await;
    let _ = approve(&c, &project, &token(&line)).await;
    until(&c, &project, |line| kind(line, "twins") == "merged").await;
    let merges = fake_gh::merges(&gh.state);
    let more = gh.asked("api graphql");
    let others = more
        .iter()
        .filter(|call| call.contains(" after=") && !call.contains("number=6 "))
        .count();
    j.guard(
        "they merge once every check passed, and only the one with more than a hundred costs more requests",
        merges.len() == 8 && extra == 0 && others == 0 && paged(&gh) > 0,
        json!({ "merges": merges.len(), "extraBefore": extra, "extraForOthers": others,
            "readMore": paged(&gh) > 0 }),
    );

    j.step("a check fails while the check command runs");
    set_check(&mut j, &c, &project, Some(HELD_CHECK)).await;
    std::fs::write(gh.beside("hold"), "").expect("hold the check");
    gh.push(&sandbox, "slow", "main", &[("slow", "work\n")]);
    open_pr(&gh.state, "slow", with_checks(9, green()));
    let slow = workstream(&mut j, &c, &project, "slow").await;
    join(&mut j, &c, &slow, MergePlace::Back).await;
    let started = eventually(MERGES, || gh.beside("ran.log").exists()).await;
    let bad = || with_checks(9, vec![ran("lint", "FAILURE", 3)]);
    open_pr(&gh.state, "slow", bad());
    std::fs::remove_file(gh.beside("hold")).expect("let the check end");
    let line = until(&c, &project, |line| {
        kind(line, "slow") == "blocked" || !token(line).is_empty()
    })
    .await;
    j.guard(
        "it is held although the command passed",
        started
            && entry(&line, "slow")["state"]["detail"] == json!("lint")
            && line["groups"] == json!([])
            && fake_gh::merges(&gh.state).len() == 8,
        json!({ "started": started, "detail": entry(&line, "slow")["state"]["detail"] }),
    );

    j.step("the user takes a held one out and puts it back, and it is closed at GitHub");
    c.take_out_merge_entry(slow.clone())
        .await
        .expect("take the held one out");
    let out = until(&c, &project, |line| kind(line, "slow").is_empty()).await;
    join(&mut j, &c, &slow, MergePlace::Back).await;
    let back = until(&c, &project, |line| kind(line, "slow") == "blocked").await;
    open_pr(
        &gh.state,
        "slow",
        FakePr {
            state: "CLOSED",
            ..bad()
        },
    );
    look_again(&c, &project).await;
    let closed = until(&c, &project, |line| kind(line, "slow").is_empty()).await;
    j.guard(
        "it leaves, is held again, and leaves for good",
        kind(&out, "slow").is_empty()
            && kind(&back, "slow") == "blocked"
            && kind(&closed, "slow").is_empty()
            && fake_gh::merges(&gh.state).len() == 8,
        json!({ "back": kind(&back, "slow"), "merges": fake_gh::merges(&gh.state).len() }),
    );

    j.step(
        "a workflow can't start, a check ends in a way the app doesn't know, and one goes stale",
    );
    let endings = [
        ("broken", 10, "STARTUP_FAILURE"),
        ("odd", 11, "SOMETHING_NEW"),
        ("aged", 12, "FAILURE"),
    ];
    let mut ids = Vec::new();
    for (branch, number, end) in endings {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        open_pr(
            &gh.state,
            branch,
            with_checks(number, vec![ran("ci", end, 1)]),
        );
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
        ids.push(id);
    }
    let ends = |line: &Value| endings.map(|(b, ..)| kind(line, b));
    let line = until(&c, &project, |line| {
        ends(line).iter().all(|k| k == "blocked") || !token(line).is_empty()
    })
    .await;
    let named = endings.map(|(b, ..)| entry(&line, b)["state"]["detail"].clone());
    let stale = vec![ran("ci", "FAILURE", 1), ran("ci", "STALE", 2)];
    open_pr(&gh.state, "aged", with_checks(12, stale));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        line["groups"][0]["workstreamIds"] == json!([ids[2]]) && !token(line).is_empty()
    })
    .await;
    let group = line["groups"][0]["workstreamIds"].clone();
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| kind(line, "aged") == "merged").await;
    j.guard(
        "the first two are held by name, and the stale one doesn't hold its pull request",
        named == ["ci"; 3].map(|n| json!(n))
            && group == json!([ids[2]])
            && ends(&line) == ["blocked", "blocked", "merged"]
            && fake_gh::merges(&gh.state).len() == 9,
        json!({ "named": named, "alone": group == json!([ids[2]]), "then": ends(&line) }),
    );

    j.step(
        "a draft and one that needs a review have a failing check, and then only the check is left",
    );
    let two = ["broken", "odd"];
    let states = |line: &Value| two.map(|b| entry(line, b)["state"]["block"].clone());
    let since = |line: &Value| two.map(|b| entry(line, b)["state"]["since"].clone());
    let failed = || vec![ran("ci", "FAILURE", 2)];
    let rerun = || vec![ran("ci", "FAILURE", 2), running("ci", 3)];
    open_pr(
        &gh.state,
        "broken",
        FakePr {
            is_draft: true,
            ..with_checks(10, failed())
        },
    );
    let unreviewed = FakePr {
        merge_state: "BLOCKED",
        review_decision: "REVIEW_REQUIRED",
        ..with_checks(11, failed())
    };
    open_pr(&gh.state, "odd", unreviewed);
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        states(line) == [json!("draft"), json!("needs_review")]
    })
    .await;
    let (out, before) = (states(&line), since(&line));
    look_again(&c, &project).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let line = until(&c, &project, |_| true).await;
    let still = since(&line) == before && titles(&line, "inLine").is_empty();
    open_pr(&gh.state, "broken", with_checks(10, failed()));
    open_pr(&gh.state, "odd", with_checks(11, rerun()));
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        states(line)[0] == json!("checks_failing") && waits(line, "odd")
    })
    .await;
    let (held, since_held) = (states(&line)[0].clone(), since(&line)[0].clone());
    look_again(&c, &project).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let line = until(&c, &project, |_| true).await;
    let stays = since(&line)[0] == since_held && titles(&line, "inLine").len() == 2;
    open_pr(&gh.state, "broken", with_checks(10, rerun()));
    look_again(&c, &project).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let line = until(&c, &project, |line| two.iter().all(|b| waits(line, b))).await;
    j.guard(
        "both come back to wait for the check that runs again, and nothing goes back and forth",
        out == [json!("draft"), json!("needs_review")]
            && still
            && held == json!("checks_failing")
            && stays
            && two.iter().all(|b| waits(&line, b))
            && line["groups"] == json!([])
            && fake_gh::merges(&gh.state).len() == 9,
        json!({ "out": out, "still": still, "held": held, "stays": stays,
            "waits": two.map(|b| waits(&line, b)), "groups": line["groups"].as_array().map(Vec::len) }),
    );
    for (branch, number) in [("broken", 10), ("odd", 11)] {
        open_pr(
            &gh.state,
            branch,
            with_checks(number, vec![ran("ci", "SUCCESS", 3)]),
        );
    }
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| {
        two.iter().all(|b| kind(line, b) == "merged")
    })
    .await;
    j.guard(
        "both merge once it passed",
        two.iter().all(|b| kind(&line, b) == "merged"),
        json!({ "merges": fake_gh::merges(&gh.state).len() }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_method() {
    let mut sandbox = Sandbox::new();
    let lines = |first: &str, last: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n{last}\n");
    let gh = stage(&mut sandbox, &[("shared", &lines("1", "9"))]);
    let mut j = Journey::new("merge_line_method", &sandbox);
    gh.push(&sandbox, "one", "main", &[("shared", &lines("one", "9"))]);
    gh.push(&sandbox, "one", "one", &[("one", "a second commit\n")]);
    gh.push(
        &sandbox,
        "one",
        "origin/one",
        &[("again", "a third commit\n")],
    );
    gh.push(&sandbox, "two", "main", &[("shared", &lines("1", "two"))]);
    gh.push(&sandbox, "zero", "main", &[("zero", "work\n")]);
    for (at, branch) in ["one", "two", "zero"].into_iter().enumerate() {
        open_pr(&gh.state, branch, not_yet(at as u32 + 1));
    }
    let slash = |name: &str| gh.beside(name).display().to_string().replace('\\', "/");
    let driver = format!(
        "sh -c 'touch \"{}\"; while [ ! -f \"{}\" ]; do sleep 0.1; done; git merge-file %A %O %B'",
        slash("combining"),
        slash("go-on")
    );
    sandbox.git(&gh.repo, &["config", "merge.slow.driver", &driver]);
    std::fs::create_dir_all(gh.repo.join(".git/info")).expect("create .git/info");
    std::fs::write(gh.repo.join(".git/info/attributes"), "shared merge=slow\n")
        .expect("slow the combining down");
    let before: usize = sandbox
        .git(&gh.repo, &["rev-list", "--count", "main"])
        .parse()
        .expect("count main's commits");
    let check = match cfg!(windows) {
        true => "git rev-list --count HEAD | Add-Content \"$env:HL_PROJECT_PATH/../counts.log\"",
        false => "git rev-list --count HEAD >> \"$HL_PROJECT_PATH/../counts.log\"",
    };
    let counts = || -> Vec<usize> {
        std::fs::read_to_string(gh.beside("counts.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|n| n.trim().parse().ok())
            .map(|n: usize| n - before)
            .collect()
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;
    let one = workstream(&mut j, &c, &project, "one").await;
    let two = workstream(&mut j, &c, &project, "two").await;
    let zero = workstream(&mut j, &c, &project, "zero").await;
    join(&mut j, &c, &one, MergePlace::Back).await;
    join(&mut j, &c, &two, MergePlace::Back).await;

    j.step("while the group is combined, one changes its method and another goes in front");
    for (at, branch) in ["one", "two", "zero"].into_iter().enumerate() {
        open_pr(&gh.state, branch, ready(at as u32 + 1));
    }
    nudge(&c, &two).await;
    let combining = eventually(MERGES, || gh.beside("combining").exists()).await;
    let rebase = Some(MergeMethod::Rebase);
    join_by(&mut j, &c, &one, MergePlace::Next, rebase).await;
    join(&mut j, &c, &zero, MergePlace::Next).await;
    std::fs::write(gh.beside("go-on"), "").expect("let the combining go on");
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "the group checked is the front as it is now, made the way it will merge",
        combining
            && line["groups"][0]["workstreamIds"] == json!([zero, one, two])
            && counts() == [5],
        json!({ "combining": combining, "group": line["groups"][0]["workstreamIds"], "commits": counts() }),
    );

    j.step("a method changed after the check voids the group and its OK");
    let first = token(&line);
    let merge = Some(MergeMethod::Merge);
    let joined = join_by(&mut j, &c, &two, after(&one), merge).await;
    let line = until(&c, &project, |line| {
        !token(line).is_empty() && token(line) != first
    })
    .await;
    let stale = approve(&c, &project, &first).await;
    j.guard(
        "it is checked again in its new form, and the old OK no longer counts",
        joined["code"].is_null()
            && counts() == [5, 6]
            && stale == Err("merge_approval_outdated".into()),
        json!({ "code": joined["code"], "commits": counts(), "stale": stale.err() }),
    );
    approve(&c, &project, &token(&line)).await.expect("approve");
    until(&c, &project, |line| kind(line, "two") == "merged").await;
    j.guard(
        "each merges the way it was checked",
        fake_gh::merges(&gh.state) == ["#3 --squash main", "#1 --rebase main", "#2 --merge main"],
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_two_remotes() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let upstream = fake_gh::upstream(&mut sandbox, &gh.state, &gh.repo);
    let mut j = Journey::new("merge_line_two_remotes", &sandbox);
    gh.push(&sandbox, "lower", "main", &[("lower", "work\n")]);
    gh.push(&sandbox, "upper", "lower", &[("upper", "work\n")]);
    let work = gh.aside(&sandbox, &[("elsewhere", "")]);
    let bare = gh.bare.display().to_string();
    let theirs = format!("{work}:refs/heads/main");
    sandbox.git(&upstream, &["fetch", "--quiet", &bare, "aside"]);
    sandbox.git(&upstream, &["push", "--quiet", ".", &theirs]);
    open_pr(&gh.state, "lower", not_yet(1));
    let upper = |pr: FakePr| FakePr {
        base: "lower",
        ..pr
    };
    open_pr(&gh.state, "upper", upper(not_yet(2)));
    let check = match cfg!(windows) {
        true => {
            "if (Test-Path elsewhere) { Add-Content \"$env:HL_PROJECT_PATH/../wrong.log\" main }"
        }
        false => "if [ -f elsewhere ]; then echo main >> \"$HL_PROJECT_PATH/../wrong.log\"; fi",
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;

    j.step(
        "the first remote is on a host that doesn't answer; the pull requests are on the second",
    );
    let mut ids = Vec::new();
    for branch in ["lower", "upper"] {
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
        ids.push(id);
    }
    open_pr(&gh.state, "lower", ready(1));
    open_pr(&gh.state, "upper", upper(ready(2)));
    nudge(&c, &ids[1]).await;
    let line = until(&c, &project, |line| {
        !token(line).is_empty() || stopped(line)
    })
    .await;
    j.guard(
        "they are checked on their own repository's main",
        !token(&line).is_empty() && !gh.beside("wrong.log").exists(),
        json!({ "lower": kind(&line, "lower"), "wrong": gh.beside("wrong.log").exists() }),
    );
    approve(&c, &project, &token(&line)).await.expect("approve");
    until(&c, &project, |line| kind(line, "upper") == "merged").await;
    let asked = [gh.asked("pr merge"), gh.asked("pr edit")].concat();
    let elsewhere = std::fs::read_to_string(gh.state.join(fake_gh::ELSEWHERE)).unwrap_or_default();
    j.guard(
        "every write names the repository they were read from, and nothing merged elsewhere",
        asked.len() == 3
            && asked.iter().all(|a| a.contains("--repo github.com/e2e/demo "))
            && elsewhere.is_empty()
            && fake_gh::merges(&gh.state) == ["#1 --squash main", "#2 --squash main"],
        json!({ "asked": asked.len(), "elsewhere": elsewhere, "merges": fake_gh::merges(&gh.state) }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_own_files() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("answer", "old\n")]);
    let mut j = Journey::new("merge_line_own_files", &sandbox);
    gh.push(&sandbox, "one", "main", &[("answer", "new\n")]);
    open_pr(&gh.state, "one", ready(1));
    std::fs::write(gh.repo.join("local.env"), "secret\n").expect("write an untracked file");
    let check = match cfg!(windows) {
        true => {
            "$p = Start-Process powershell -ArgumentList '-NoProfile','-Command','Start-Sleep 300' -PassThru -WindowStyle Hidden\n$p.Id | Set-Content \"$env:HL_PROJECT_PATH/../left.pid\"\nif (-not (Test-Path local.env)) { 'NO ENV'; exit 1 }\nif ((Get-Content answer) -ne 'new') { 'OLD ANSWER'; exit 1 }"
        }
        false => {
            "sh -c 'set -m; sleep 300 >/dev/null 2>&1 & echo $!' > \"$HL_PROJECT_PATH/../left.pid\" 2>/dev/null\ntest -f local.env || { echo NO ENV; exit 1; }\ntest \"$(cat answer)\" = new || { echo OLD ANSWER; exit 1; }"
        }
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;
    gh.settings(Some(check), &["answer", "local.*"]);

    j.step("the project copies a file into new worktrees that the pull request changes");
    let one = workstream(&mut j, &c, &project, "one").await;
    join(&mut j, &c, &one, MergePlace::Back).await;
    let line = until(&c, &project, |line| {
        stopped(line) || !token(line).is_empty()
    })
    .await;
    j.guard(
        "the check reads the pull request's own version, and still gets the untracked file",
        kind(&line, "one") == "needs_ok",
        json!({ "one": entry(&line, "one")["state"]["kind"], "stopped": line["state"]["detail"] }),
    );
    let left: Option<u32> = std::fs::read_to_string(gh.beside("left.pid"))
        .ok()
        .and_then(|pid| pid.trim().parse().ok());
    let ended = left.is_some_and(|pid| !alive(pid));
    if let Some(pid) = left.filter(|_| !ended) {
        force_kill(pid);
    }
    j.guard(
        "a process the check left in the background ended with it",
        ended,
        json!({ "started": left.is_some(), "ended": ended }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_check_changed() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_check_changed", &sandbox);
    gh.push(&sandbox, "one", "main", &[("one", "work\n")]);
    open_pr(&gh.state, "one", ready(1));
    let logs = |name: &str| match cfg!(windows) {
        true => format!("Add-Content \"$env:HL_PROJECT_PATH/../ran.log\" {name}"),
        false => format!("echo {name} >> \"$HL_PROJECT_PATH/../ran.log\""),
    };
    let ran = || -> Vec<String> {
        std::fs::read_to_string(gh.beside("ran.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_string())
            .collect()
    };
    let (first, second, third, fourth) =
        (logs("first"), logs("second"), logs("third"), logs("fourth"));
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;

    j.step("the settings file holds a check nobody approved here");
    gh.settings(Some(&first), &[]);
    let one = workstream(&mut j, &c, &project, "one").await;
    join(&mut j, &c, &one, MergePlace::Back).await;
    let line = until(&c, &project, |line| {
        stopped(line) || !token(line).is_empty()
    })
    .await;
    let unseen = resume(&c, &project, &Value::Null).await;
    j.guard(
        "the line stops and shows it, runs nothing, and only an OK for what it shows goes on",
        line["state"]["stop"] == json!("check_changed")
            && line["state"]["detail"] == json!(first)
            && unseen == Err("merge_approval_outdated".into())
            && ran().is_empty(),
        json!({ "stop": line["state"]["stop"], "unseen": unseen.err(), "ran": ran() }),
    );
    let _ = resume(&c, &project, &line).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;

    j.step("somebody changes it after the group passed, and the user says OK to the group");
    gh.settings(Some(&second), &[]);
    let _ = approve(&c, &project, &token(&line)).await;
    let changed = until(&c, &project, |line| {
        stopped(line) || kind(line, "one") == "merged"
    })
    .await;
    j.guard(
        "nothing merges, and the new command is shown and hasn't run",
        changed["state"]["detail"] == json!(second)
            && changed["groups"] == json!([])
            && fake_gh::merges(&gh.state).is_empty()
            && ran() == ["first"],
        json!({ "stop": changed["state"]["stop"], "merges": fake_gh::merges(&gh.state), "ran": ran() }),
    );

    j.step("it changes once more before the user approves the one they were shown");
    gh.settings(Some(&third), &[]);
    let early = resume(&c, &project, &changed).await.map(|_| "accepted");
    let newer = until(&c, &project, |line| {
        stopped(line) && line["state"]["detail"] != json!(second)
    })
    .await;
    let twice = resume(&c, &project, &changed).await;
    gh.settings(Some(&fourth), &[]);
    nudge(&c, &one).await;
    let again = until(&c, &project, |line| {
        line["state"]["detail"] == json!(fourth)
    })
    .await;
    j.guard(
        "an approval counts only for the command in the file, and the stopped line shows the newest",
        early == Err("merge_approval_outdated".into())
            && again["state"]["detail"] == json!(fourth)
            && newer["state"]["approval"] != changed["state"]["approval"]
            && again["state"]["approval"] != newer["state"]["approval"]
            && twice == Err("merge_approval_outdated".into())
            && ran() == ["first"],
        json!({ "early": early.err(), "shows": again["state"]["detail"] == json!(fourth), "twice": twice.err(), "ran": ran() }),
    );

    j.step("then somebody takes the check away");
    gh.settings(None, &[]);
    nudge(&c, &one).await;
    let gone = until(&c, &project, |line| {
        stopped(line) && line["state"]["detail"] != json!(fourth)
    })
    .await;
    let _ = resume(&c, &project, &gone).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let unchecked = token(&line);
    j.guard(
        "that stops it too; once approved, the group passes with no check",
        gone["state"]["stop"] == json!("check_changed")
            && gone["state"]["detail"] == json!("The check command was removed.")
            && kind(&line, "one") == "needs_ok"
            && ran() == ["first"],
        json!({ "detail": gone["state"]["detail"], "ran": ran() }),
    );

    j.step("the user saves a check in the settings");
    set_check(&mut j, &c, &project, Some(&second)).await;
    let line = until(&c, &project, |line| {
        !token(line).is_empty() && token(line) != unchecked
    })
    .await;
    let stale = approve(&c, &project, &unchecked).await;
    let merged = fake_gh::merges(&gh.state).len();
    j.guard(
        "saving approves it; the group that passed without it is checked again and needs a new OK",
        ran() == ["first", "second"]
            && stale == Err("merge_approval_outdated".into())
            && merged == 0,
        json!({ "ran": ran(), "stale": stale.err(), "merged": merged }),
    );
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| kind(line, "one") == "merged").await;
    j.guard(
        "then it merges",
        kind(&line, "one") == "merged",
        json!({ "merges": fake_gh::merges(&gh.state) }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_trouble() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_trouble", &sandbox);
    gh.push(&sandbox, "lower", "main", &[("lower", "work\n")]);
    gh.push(&sandbox, "upper", "lower", &[("upper", "work\n")]);
    let upper = |pr: FakePr| FakePr {
        base: "lower",
        ..pr
    };
    open_pr(&gh.state, "lower", not_yet(1));
    open_pr(&gh.state, "upper", upper(not_yet(2)));
    let check = match cfg!(windows) {
        true => {
            "if (Test-Path \"$env:HL_PROJECT_PATH/../full\") { 'No space left on device'; exit 1 }\nif (Test-Path \"$env:HL_PROJECT_PATH/../broken\") { exit 127 }"
        }
        false => {
            "if [ -f \"$HL_PROJECT_PATH/../full\" ]; then echo 'No space left on device'; exit 1; fi\nif [ -f \"$HL_PROJECT_PATH/../broken\" ]; then exit 127; fi"
        }
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let mut events = c.take_events().expect("the client's runtime events");
    announce(&mut j, &c).await;
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;
    let mut ids = Vec::new();
    for branch in ["lower", "upper"] {
        let id = workstream(&mut j, &c, &project, branch).await;
        join(&mut j, &c, &id, MergePlace::Back).await;
        ids.push(id);
    }

    j.step("the disk fills up while the group is checked");
    std::fs::write(gh.beside("full"), "").expect("fill the disk");
    open_pr(&gh.state, "lower", ready(1));
    open_pr(&gh.state, "upper", upper(ready(2)));
    nudge(&c, &ids[1]).await;
    let held = until(&c, &project, |line| {
        line["state"]["hold"] == json!("disk_full")
    })
    .await;
    std::fs::remove_file(gh.beside("full")).expect("free the disk");
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "nobody is to blame, and once there is room the group is checked again by itself",
        held["state"]["hold"] == json!("disk_full")
            && kind(&held, "lower") == "waiting"
            && kind(&line, "lower") == "needs_ok",
        json!({ "held": kind(&held, "lower"), "then": kind(&line, "lower") }),
    );

    j.step("the line is stopped when the lower one is merged by hand");
    std::fs::write(gh.beside("broken"), "").expect("break the check");
    gh.push(&sandbox, "upper", "origin/upper", &[("upper", "more\n")]);
    look_again(&c, &project).await;
    let line = until(&c, &project, stopped).await;
    sandbox.git(&gh.bare, &["push", "--quiet", ".", "lower:main"]);
    let by_hand = FakePr {
        state: "MERGED",
        ..ready(1)
    };
    open_pr(&gh.state, "lower", by_hand);
    nudge(&c, &ids[1]).await;
    until(&c, &project, |line| kind(line, "lower") == "merged").await;
    nudge(&c, &ids[1]).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let quiet = gh.asked("pr edit").is_empty();
    j.guard(
        "a stopped line sees it and writes nothing to GitHub",
        line["state"]["stop"] == json!("check_broken") && quiet,
        json!({ "stop": line["state"]["stop"], "quiet": quiet }),
    );
    let told = queue_notices(&mut events, Duration::from_secs(1)).await;
    server.shutdown(&c).await;
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let mut events = c.take_events().expect("the client's runtime events");
    announce(&mut j, &c).await;
    nudge(&c, &ids[1]).await;
    let after_restart = queue_notices(&mut events, Duration::from_secs(5)).await;
    j.guard(
        "the user is told once that the queue wants an OK and once why it stopped, and a restart repeats neither",
        told.len() == 2
            && told[0]["title"] == json!("Merge queue needs your OK")
            && told[1]["title"] == json!("Merge queue stopped")
            && told.iter().all(|n| n["about"]["kind"] == json!("mergeQueue"))
            && after_restart.is_empty(),
        json!({ "told": told, "afterRestart": after_restart }),
    );
    std::fs::remove_file(gh.beside("broken")).expect("mend the check");
    gh.settings(Some("exit 0"), &[]);
    look_again(&c, &project).await;
    let line = until(&c, &project, |line| {
        line["state"]["stop"] == json!("check_changed")
    })
    .await;
    j.guard(
        "started again with another check in the file, it says so before it writes to GitHub",
        line["state"]["stop"] == json!("check_changed") && gh.asked("pr edit").is_empty(),
        json!({ "state": line["state"]["kind"], "edits": gh.asked("pr edit").len() }),
    );
    let _ = resume(&c, &project, &line).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "started again, it moves the upper one onto main and checks it",
        kind(&line, "upper") == "needs_ok" && gh.asked("pr edit").len() == 1,
        json!({ "upper": kind(&line, "upper"), "edits": gh.asked("pr edit").len() }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_late_answer() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_late_answer", &sandbox);
    gh.push(&sandbox, "one", "main", &[("one", "work\n")]);
    open_pr(&gh.state, "one", ready(1));
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    let one = workstream(&mut j, &c, &project, "one").await;
    join(&mut j, &c, &one, MergePlace::Back).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;

    j.step("gh runs out of time, and GitHub finishes the merge a little later");
    std::fs::write(gh.state.join(fake_gh::LAND_LATE), "75").expect("hold the merge back");
    approve(&c, &project, &token(&line)).await.expect("approve");
    until(&c, &project, |line| kind(line, "one") == "merged").await;
    let line = until(&c, &project, |line| kind(line, "one") == "merged").await;
    j.guard(
        "the line waits from when the answer was lost, so it asks only once",
        kind(&line, "one") == "merged"
            && gh.asked("pr merge").len() == 1
            && fake_gh::merges(&gh.state).len() == 1,
        json!({ "asked": gh.asked("pr merge").len(), "merges": fake_gh::merges(&gh.state) }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_wrong_remote() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let theirs = fake_gh::upstream(&mut sandbox, &gh.state, &gh.repo);
    let mut j = Journey::new("merge_line_wrong_remote", &sandbox);
    for (at, branch) in ["one", "two"].into_iter().enumerate() {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        open_pr(&gh.state, branch, ready(at as u32 + 1));
    }
    let work = gh.aside(&sandbox, &[("elsewhere", "")]);
    let bare = gh.bare.display().to_string();
    sandbox.git(&theirs, &["fetch", "--quiet", &bare, "aside"]);
    let main = format!("{work}:refs/heads/main");
    sandbox.git(&theirs, &["push", "--quiet", ".", &main]);
    let named = "https://github.com/e2e/demo.git";
    sandbox.git(&gh.repo, &["remote", "set-url", "origin", named]);
    let alias = "git@github-work:old/demo.git";
    for (key, value) in [
        (
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", theirs.display()),
        ),
        ("GIT_CONFIG_VALUE_0", named.to_string()),
        ("GIT_CONFIG_KEY_1", format!("url.{bare}.insteadOf")),
        ("GIT_CONFIG_VALUE_1", alias.to_string()),
    ] {
        sandbox.set_env(key, value);
    }
    let check = match cfg!(windows) {
        true => {
            "Add-Content \"$env:HL_PROJECT_PATH/../checks.log\" run\nif (Test-Path elsewhere) { Add-Content \"$env:HL_PROJECT_PATH/../wrong.log\" main }"
        }
        false => {
            "echo run >> \"$HL_PROJECT_PATH/../checks.log\"\nif [ -f elsewhere ]; then echo main >> \"$HL_PROJECT_PATH/../wrong.log\"; fi"
        }
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;

    j.step("git's own settings send the remote with the right name to another repository");
    let one = workstream(&mut j, &c, &project, "one").await;
    join(&mut j, &c, &one, MergePlace::Back).await;
    let held = |line: &Value| line["state"]["hold"] == json!("no_remote");
    let line = until(&c, &project, |line| held(line) || !token(line).is_empty()).await;
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| {
        held(line) || kind(line, "one") == "merged"
    })
    .await;
    let detail = text(&line, "/state/detail").to_string();
    let (here, there) = (gh.tip(&sandbox, "main"), work);
    let says = [&here[..10], &there[..10], "github.com/e2e/demo", "origin"]
        .iter()
        .all(|part| detail.contains(part));
    let merges = fake_gh::merges(&gh.state);
    j.guard(
        "the line waits, says both commits, and tests and merges nothing",
        held(&line) && says && gh.checks() == 0 && merges.is_empty(),
        json!({ "state": line["state"]["hold"], "says": says, "checks": gh.checks(), "merges": merges }),
    );

    j.step("another remote leads there, by an ssh alias and an old name");
    sandbox.git(&gh.repo, &["remote", "add", "work", alias]);
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| kind(line, "one") == "merged").await;
    j.guard(
        "the line carries on by itself and tests the pull request's own main",
        kind(&line, "one") == "merged" && gh.checks() == 1 && !gh.beside("wrong.log").exists(),
        json!({ "checks": gh.checks(), "merges": fake_gh::merges(&gh.state) }),
    );

    j.step(
        "the first remote has the newest main, and only the other has the pull request's commit",
    );
    sandbox.git(&theirs, &["fetch", "--quiet", &bare, "+main:main"]);
    let two = workstream(&mut j, &c, &project, "two").await;
    let args = [
        "commit-tree",
        "two^{tree}",
        "-p",
        "two",
        "-m",
        "From elsewhere",
    ];
    let newest = sandbox.git(&gh.bare, &args);
    sandbox.git(&gh.bare, &["update-ref", "refs/heads/two", &newest]);
    join(&mut j, &c, &two, MergePlace::Back).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| kind(line, "two") == "merged").await;
    j.guard(
        "the line gets the commit from the other one and merges it",
        kind(&line, "two") == "merged",
        json!({ "two": kind(&line, "two"), "merges": fake_gh::merges(&gh.state) }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_busy_target() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_busy_target", &sandbox);
    gh.push(&sandbox, "one", "main", &[("one", "work\n")]);
    open_pr(&gh.state, "one", ready(1));
    let mut tips = Vec::new();
    sandbox.git(
        &gh.repo,
        &["fetch", "--quiet", "--refmap=", "origin", "main"],
    );
    let mut from = "FETCH_HEAD".to_string();
    for at in 0..5 {
        let branch = format!("push-{at}");
        gh.push(&sandbox, &branch, &from, &[(&branch, "work\n")]);
        tips.push(gh.tip(&sandbox, &branch));
        from = branch;
    }
    let check = match cfg!(windows) {
        true => "exit 0",
        false => "true",
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;
    let one = workstream(&mut j, &c, &project, "one").await;

    j.step("somebody pushes to main right after each time GitHub says where it is");
    let queue = gh.state.join(fake_gh::PUSH_ON_READ);
    std::fs::write(&queue, tips.join("\n")).expect("queue the pushes");
    join(&mut j, &c, &one, MergePlace::Back).await;
    let line = until(&c, &project, |line| {
        line["state"]["kind"] == json!("held") || !token(line).is_empty()
    })
    .await;
    let _ = approve(&c, &project, &token(&line)).await;
    let line = until(&c, &project, |line| {
        line["state"]["kind"] == json!("held") || kind(line, "one") == "merged"
    })
    .await;
    let main = gh.on_main(&sandbox);
    let pushed = std::fs::read_to_string(&queue).is_ok_and(|left| left.is_empty());
    j.guard(
        "the line isn't held, and merges on the newest main",
        kind(&line, "one") == "merged" && pushed && main.contains(&"push-4".to_string()),
        json!({ "one": kind(&line, "one"), "pushed": pushed, "main": main }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_linked_copy() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_linked_copy", &sandbox);
    let outside = gh.beside("outside");
    std::fs::create_dir_all(&outside).expect("create a folder outside");
    for file in ["file", "in-folder"] {
        std::fs::write(outside.join(file), "mine\n").expect("write a file outside");
    }
    let git = |args: &[&str]| sandbox.git(&gh.repo, args);
    git(&["checkout", "--quiet", "--detach", "main"]);
    for (name, to) in [
        ("LOCAL.env", outside.join("file")),
        ("SECRETS", outside.clone()),
    ] {
        let text = gh.beside("link-text");
        std::fs::write(&text, to.display().to_string()).expect("write the link's text");
        let blob = git(&[
            "hash-object",
            "-w",
            "--no-filters",
            &text.display().to_string(),
        ]);
        let entry = format!("120000,{blob},{name}");
        git(&["update-index", "--add", "--cacheinfo", &entry]);
    }
    git(&["commit", "--quiet", "--message", "Links out"]);
    git(&["push", "--quiet", "origin", "HEAD:refs/heads/one"]);
    git(&["branch", "one"]);
    git(&["checkout", "--quiet", "--force", "main"]);
    open_pr(&gh.state, "one", ready(1));
    std::fs::create_dir_all(gh.repo.join("secrets")).expect("create a folder");
    for file in ["local.env", "plain.env", "secrets/in-folder"] {
        std::fs::write(gh.repo.join(file), "copied\n").expect("write an untracked file");
    }
    let check = match cfg!(windows) {
        true => "if (-not (Test-Path plain.env)) { exit 1 }",
        false => "test -f plain.env",
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;

    j.step("a pull request adds links named like the files the project copies, in capitals");
    let one = workstream(&mut j, &c, &project, "one").await;
    gh.settings(Some(check), &["local.env", "plain.env", "secrets"]);
    join(&mut j, &c, &one, MergePlace::Back).await;
    let line = until(&c, &project, |line| {
        stopped(line) || !token(line).is_empty()
    })
    .await;
    let kept = ["file", "in-folder"]
        .map(|file| std::fs::read_to_string(outside.join(file)).is_ok_and(|text| text == "mine\n"));
    j.guard(
        "nothing outside the checkout is written, and the other file is still copied",
        kept == [true, true] && kind(&line, "one") == "needs_ok",
        json!({ "kept": kept, "one": kind(&line, "one") }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_check_replaced() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_check_replaced", &sandbox);
    for (at, branch) in ["one", "two"].into_iter().enumerate() {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        open_pr(&gh.state, branch, ready(at as u32 + 1));
    }
    let logs = |word: &str| match cfg!(windows) {
        true => format!("Add-Content \"$env:HL_PROJECT_PATH/../ran.log\" {word}"),
        false => format!("echo {word} >> \"$HL_PROJECT_PATH/../ran.log\""),
    };
    let (second, third) = (logs("second"), logs("third"));
    let ran = || -> Vec<String> {
        std::fs::read_to_string(gh.beside("ran.log"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_string())
            .collect()
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(HELD_CHECK)).await;
    let one = workstream(&mut j, &c, &project, "one").await;
    join(&mut j, &c, &one, MergePlace::Back).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;

    j.step("main is owed a check, and the user saves another command while it runs");
    std::fs::write(gh.beside("hold"), "").expect("hold the check");
    let push = gh.aside(&sandbox, &[("aside", "work\n")]);
    std::fs::write(gh.state.join(fake_gh::PUSH_FIRST), push).expect("push before the merge");
    approve(&c, &project, &token(&line)).await.expect("approve");
    let started = eventually(MERGES, || ran().len() == 2).await;
    set_check(&mut j, &c, &project, Some(&second)).await;
    std::fs::remove_file(gh.beside("hold")).expect("let the check end");
    let again = eventually(IO, || ran().len() == 3).await;
    j.guard(
        "main passed the old one, so the new one still checks it",
        started && again && ran() == ["first", "first", "second"],
        json!({ "ran": ran() }),
    );

    j.step("the user saves another command after the checkout and before the check starts");
    std::fs::write(gh.beside("hold-checkout"), "").expect("hold the checkout");
    let at = gh.beside("").display().to_string().replace('\\', "/");
    let hook = gh.repo.join(".git/hooks/post-checkout");
    let script = format!(
        "#!/bin/sh\ncase \"$PWD\" in *merge-lines*) : > \"{at}/checked-out\"\nwhile [ -f \"{at}/hold-checkout\" ]; do sleep 0.1; done;; esac\n"
    );
    std::fs::create_dir_all(hook.parent().expect("a hooks folder")).expect("create the folder");
    std::fs::write(&hook, script).expect("write the hook");
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("let the hook run");
    let two = workstream(&mut j, &c, &project, "two").await;
    join(&mut j, &c, &two, MergePlace::Back).await;
    let reached = eventually(MERGES, || gh.beside("checked-out").exists()).await;
    set_check(&mut j, &c, &project, Some(&third)).await;
    std::fs::remove_file(gh.beside("hold-checkout")).expect("let the checkout end");
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    j.guard(
        "the old one never starts, and the group is checked with the new one",
        reached && !token(&line).is_empty() && ran() == ["first", "first", "second", "third"],
        json!({ "reached": reached, "ran": ran() }),
    );
    server.shutdown(&c).await;
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_shutdown() {
    let mut sandbox = Sandbox::new();
    let gh = stage(&mut sandbox, &[("README.md", "# demo\n")]);
    let mut j = Journey::new("merge_line_shutdown", &sandbox);
    gh.push(&sandbox, "one", "main", &[("one", "work\n")]);
    open_pr(&gh.state, "one", ready(1));
    let check = match cfg!(windows) {
        true => {
            "$p = Start-Process powershell -ArgumentList '-NoProfile','-Command','Start-Sleep 300' -PassThru -WindowStyle Hidden\n\"$PID $($p.Id) $($p.Id)\" | Set-Content \"$env:HL_PROJECT_PATH/../pids\"\nStart-Sleep 300"
        }
        false => {
            "sleep 300 &\nown=$(sh -c 'set -m; sleep 300 >/dev/null 2>&1 & echo $!' 2>/dev/null)\necho \"$$ $! $own\" > \"$HL_PROJECT_PATH/../pids\"\nwait"
        }
    };
    let pids = || -> Vec<u32> {
        std::fs::read_to_string(gh.beside("pids"))
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|pid| pid.parse().ok())
            .collect()
    };
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    set_check(&mut j, &c, &project, Some(check)).await;
    let one = workstream(&mut j, &c, &project, "one").await;
    join(&mut j, &c, &one, MergePlace::Back).await;

    j.step("the server shuts down while a check runs");
    let running = eventually(MERGES, || pids().len() == 3).await;
    server.shutdown(&c).await;
    eventually(Duration::from_secs(5), || !pids().iter().any(|&p| alive(p))).await;
    let left: Vec<bool> = pids().iter().map(|&pid| alive(pid)).collect();
    pids()
        .iter()
        .filter(|&&pid| alive(pid))
        .for_each(|&pid| force_kill(pid));
    j.guard(
        "the check, what it left in the background and what leads its own group all end",
        running && left == [false, false, false],
        json!({ "running": running, "left": left }),
    );
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_archive_on_merge() {
    let mut sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let archive_script = if cfg!(windows) {
        r#"[scripts]
archive = 'if (Test-Path -LiteralPath "$env:HOME/hold-archive") { New-Item -ItemType File -Force -Path "$env:HOME/archive-entered" | Out-Null; while (-not (Test-Path -LiteralPath "$env:HOME/release-archive")) { Start-Sleep -Milliseconds 100 } }'
"#
    } else {
        r#"[scripts]
archive = 'if [ -f "$HOME/hold-archive" ]; then : > "$HOME/archive-entered"; while [ ! -f "$HOME/release-archive" ]; do sleep 0.1; done; fi'
"#
    };
    let gh = stage(
        &mut sandbox,
        &[
            ("README.md", "# demo\n"),
            (".hyprlayer/settings.toml", archive_script),
        ],
    );
    let mut j = Journey::new("merge_line_archive_on_merge", &sandbox);
    gh.push(&sandbox, "oldoff", "main", &[("oldoff", "work\n")]);
    gh.push(&sandbox, "offmerge", "main", &[("offmerge", "work\n")]);
    gh.push(&sandbox, "qmerge", "main", &[("qmerge", "work\n")]);
    gh.push(&sandbox, "waiter", "main", &[("waiter", "work\n")]);
    gh.push(&sandbox, "rebusy", "main", &[("rebusy", "work\n")]);
    gh.push(&sandbox, "midscript", "main", &[("midscript", "work\n")]);
    gh.push(
        &sandbox,
        "freshmerged",
        "main",
        &[("freshmerged", "work\n")],
    );
    gh.push(
        &sandbox,
        "fastrestart",
        "main",
        &[("fastrestart", "work\n")],
    );
    open_pr(&gh.state, "oldoff", ready(20));
    open_pr(&gh.state, "offmerge", ready(27));
    open_pr(&gh.state, "qmerge", ready(21));
    open_pr(&gh.state, "waiter", ready(22));
    open_pr(&gh.state, "rebusy", ready(23));
    open_pr(&gh.state, "midscript", ready(25));
    open_pr(&gh.state, "fastrestart", ready(28));
    fake_gh::set_pr(
        &gh.state,
        "26",
        &FakePr {
            head: Some("freshmerged"),
            state: "MERGED",
            merged_at: Some("2099-01-01T00:00:00Z"),
            ..ready(26)
        },
    );

    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    let oldoff = workstream(&mut j, &c, &project, "oldoff").await;
    let offmerge = workstream(&mut j, &c, &project, "offmerge").await;
    c.set_foreground(true).await.expect("focus before toggle");
    c.fetch_workstream_remote(offmerge.clone())
        .await
        .expect("poll offmerge open while setting off");
    let _ = eventually(IO, || {
        std::fs::read_to_string(gh.state.join("calls.log"))
            .unwrap_or_default()
            .contains("branch=offmerge")
    })
    .await;
    open_pr(
        &gh.state,
        "offmerge",
        FakePr {
            state: "MERGED",
            merged_at: Some("2020-01-01T00:00:00Z"),
            ..ready(27)
        },
    );
    c.set_foreground(false)
        .await
        .expect("unfocus before toggle");

    let mut settings = c.get_app_settings().await.expect("get_app_settings");
    settings.git.archive_on_merge = true;
    c.set_app_settings(settings)
        .await
        .expect("enable archive_on_merge");

    gh.push(&sandbox, "newoff", "main", &[("newoff", "work\n")]);
    open_pr(&gh.state, "newoff", ready(24));
    let newoff = workstream(&mut j, &c, &project, "newoff").await;
    let qmerge = workstream(&mut j, &c, &project, "qmerge").await;
    let waiter = workstream(&mut j, &c, &project, "waiter").await;
    let rebusy = workstream(&mut j, &c, &project, "rebusy").await;
    let midscript = workstream(&mut j, &c, &project, "midscript").await;
    let freshmerged = workstream(&mut j, &c, &project, "freshmerged").await;
    let fastrestart = workstream(&mut j, &c, &project, "fastrestart").await;

    async fn is_archived(client: &RpcClient, id: &str) -> bool {
        client
            .list_archived_workstreams()
            .await
            .unwrap_or_default()
            .iter()
            .any(|a| a.item.id == id)
    }
    async fn wait_archived(client: &RpcClient, id: &str) -> bool {
        let deadline = tokio::time::Instant::now() + IO;
        while tokio::time::Instant::now() < deadline {
            if is_archived(client, id).await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    j.step("attaching an already-merged PR to a fresh workstream leaves it active, and a merge while the setting was off stays");
    c.attach_workstream_pr(freshmerged.clone(), 26)
        .await
        .expect("attach freshmerged PR");
    c.set_foreground(true).await.expect("focus for offmerge");
    c.fetch_workstream_remote(offmerge.clone())
        .await
        .expect("kick offmerge pr");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let fresh_kept = !is_archived(&c, &freshmerged).await;
    let offmerge_kept = !is_archived(&c, &offmerge).await;
    c.set_foreground(false)
        .await
        .expect("unfocus after offmerge");
    j.guard(
        "attaching an already-merged PR and a merge from before enabling both stay active",
        fresh_kept && offmerge_kept,
        json!({ "freshKept": fresh_kept, "offmergeKept": offmerge_kept }),
    );

    j.step("a message sent while the archive script runs defers the archive and is answered");
    goal_stub::control(&sandbox, "idle-turn", "");
    let (mid_session, _, _, mut mid_events) = c
        .start_stage_session_stream(
            midscript.clone(),
            Stage::General,
            "first turn".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start midscript session");
    c.launch_and_converse(mid_session.id.clone())
        .await
        .expect("launch midscript session");
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = mid_events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return;
            }
        }
    })
    .await;
    std::fs::write(sandbox.home.join("hold-archive"), "").expect("hold archive script");
    open_pr(
        &gh.state,
        "midscript",
        FakePr {
            state: "MERGED",
            merged_at: Some("2099-01-01T00:00:00Z"),
            ..ready(25)
        },
    );
    c.set_foreground(true)
        .await
        .expect("focus for midscript poll");
    c.fetch_workstream_remote(midscript.clone())
        .await
        .expect("kick midscript pr");
    let entered = eventually(IO, || sandbox.home.join("archive-entered").exists()).await;
    goal_stub::control(&sandbox, "hold", "");
    let sent_mid_script = c
        .send_user_message(
            mid_session.id.clone(),
            "sent during archive script".into(),
            vec![],
            None,
            None,
            None,
        )
        .await
        .is_ok();
    std::fs::remove_file(sandbox.home.join("hold-archive")).expect("unhold future scripts");
    std::fs::write(sandbox.home.join("release-archive"), "").expect("release archive script");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let deferred_mid_script = !is_archived(&c, &midscript).await;
    goal_stub::control(&sandbox, "release", "");
    let mut answered_mid_script = false;
    let _ = tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(event) = mid_events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                answered_mid_script = true;
                return;
            }
        }
    })
    .await;
    let _ = std::fs::remove_file(sandbox.root.join("goal-control").join("hold"));
    let _ = std::fs::remove_file(sandbox.root.join("goal-control").join("release"));
    let _ = std::fs::remove_file(sandbox.home.join("archive-entered"));
    let _ = std::fs::remove_file(sandbox.home.join("release-archive"));
    let archived_after_answer = wait_archived(&c, &midscript).await;
    drop(mid_events);
    c.set_foreground(false)
        .await
        .expect("unfocus after midscript");
    j.guard(
        "the archive defers when a message lands during the archive script, answers it, and archives once idle",
        entered && sent_mid_script && deferred_mid_script && answered_mid_script && archived_after_answer,
        json!({
            "entered": entered,
            "sentMidScript": sent_mid_script,
            "deferredMidScript": deferred_mid_script,
            "answeredMidScript": answered_mid_script,
            "archivedAfterAnswer": archived_after_answer,
        }),
    );

    j.step("merge queue archives the merged workstream and keeps its merged record");
    join(&mut j, &c, &qmerge, MergePlace::Back).await;
    let line = until(&c, &project, |line| !token(line).is_empty()).await;
    approve(&c, &project, &token(&line)).await.expect("approve");
    let merged_line = until(&c, &project, |line| kind(line, "qmerge") == "merged").await;
    let qmerge_archived = wait_archived(&c, &qmerge).await;
    let line_after = lines(&mut j, &c, &project).await;
    let record_kept = kind(&line_after[0], "qmerge") == "merged";
    j.guard(
        "qmerge archives after the queue merges it and stays recorded merged in out",
        kind(&merged_line, "qmerge") == "merged" && qmerge_archived && record_kept,
        json!({ "archived": qmerge_archived, "recordKept": record_kept }),
    );

    j.step("an idle terminal permits archiving and a foreground command delays it until exit");
    let release_terminal = sandbox.home.join("release-terminal");
    let terminal_started = sandbox.home.join("terminal-started");
    let (filename, command, script) = if cfg!(windows) {
        (
            "hold-terminal.ps1",
            r#"& (Get-Process -Id $PID).Path -NoProfile -ExecutionPolicy Bypass -File "$env:HOME/hold-terminal.ps1""#,
            r#"New-Item -ItemType File -Force -Path "$env:HOME/terminal-started" | Out-Null
while (-not (Test-Path -LiteralPath "$env:HOME/release-terminal")) { Start-Sleep -Milliseconds 100 }"#,
        )
    } else {
        (
            "hold-terminal.sh",
            r#"/bin/sh "$HOME/hold-terminal.sh""#,
            r#": > "$HOME/terminal-started"
while [ ! -f "$HOME/release-terminal" ]; do sleep 0.1; done"#,
        )
    };
    std::fs::write(sandbox.home.join(filename), script).expect("write foreground command");
    c.set_foreground(false)
        .await
        .expect("unfocus for terminal PRs");
    let mut terminal_checks = Vec::new();
    for (branch, number) in [("idle-terminal", 29), ("busy-terminal", 30)] {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
        open_pr(&gh.state, branch, ready(number));
        let id = workstream(&mut j, &c, &project, branch).await;
        let open = json!({ "number": number, "state": "open" });
        assert_eq!(kicked_until(&c, &project, &id, &open).await, open);
        let (terminal, _, stream) = c
            .terminal_open_stream(id.clone(), 80, 24)
            .await
            .expect("open terminal");
        let busy = branch == "busy-terminal";
        if busy {
            c.terminal_write(terminal, STANDARD.encode(format!("{command}\r")))
                .await
                .expect("start foreground command");
            assert!(eventually(IO, || terminal_started.exists()).await);
        }
        open_pr(
            &gh.state,
            branch,
            FakePr {
                state: "MERGED",
                merged_at: Some("2099-01-01T00:00:00Z"),
                ..ready(number)
            },
        );
        c.fetch_workstream_remote(id.clone())
            .await
            .expect("poll merged terminal PR");
        if busy {
            let seen = tokio::time::timeout(IO, async {
                loop {
                    if matches!(
                        c.workstream_pr_status(id.clone()).await,
                        Ok(hyprlayer_core::pr::PrLookup::Found { pr })
                            if pr.state == hyprlayer_core::pr::PrState::Merged
                    ) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await;
            assert!(seen.is_ok(), "server did not observe merged terminal PR");
            let stayed = tokio::time::timeout(Duration::from_secs(3), wait_archived(&c, &id))
                .await
                .is_err();
            std::fs::write(&release_terminal, "").expect("release foreground command");
            terminal_checks.push(stayed);
        }
        terminal_checks.push(wait_archived(&c, &id).await);
        drop(stream);
    }
    j.guard(
        "the idle terminal archives and the busy terminal archives only after its command exits",
        terminal_checks == [true, true, true],
        json!({
            "idleArchived": terminal_checks[0],
            "busyStayed": terminal_checks[1],
            "busyArchivedAfterExit": terminal_checks[2],
        }),
    );

    j.step("a busy agent defers auto-archive until it finishes its turn");
    goal_stub::control(&sandbox, "idle-turn", "");
    goal_stub::control(&sandbox, "hold", "");
    let (waiter_session, _, _, mut waiter_events) = c
        .start_stage_session_stream(
            waiter.clone(),
            Stage::General,
            "E2E_HOLD".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start waiter session");
    c.launch_and_converse(waiter_session.id.clone())
        .await
        .expect("launch waiter session");
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = waiter_events.recv().await {
            if matches!(event, SessionEvent::Init { .. }) {
                return;
            }
        }
    })
    .await;
    open_pr(
        &gh.state,
        "waiter",
        FakePr {
            state: "MERGED",
            merged_at: Some("2099-01-01T00:00:00Z"),
            ..ready(22)
        },
    );
    c.set_foreground(true).await.expect("focus for waiter");
    c.fetch_workstream_remote(waiter.clone())
        .await
        .expect("kick waiter merged PR");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let stayed_while_busy = !is_archived(&c, &waiter).await;
    goal_stub::control(&sandbox, "release", "");
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = waiter_events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return;
            }
        }
    })
    .await;
    let archived_when_idle = wait_archived(&c, &waiter).await;
    c.set_foreground(false).await.expect("unfocus after waiter");
    j.guard(
        "waiter stays active while mid-turn and archives once idle",
        stayed_while_busy && archived_when_idle,
        json!({ "stayedWhileBusy": stayed_while_busy, "archivedWhenIdle": archived_when_idle }),
    );

    j.step("pending busy archive, restart right after merge is seen, and merges while the server is off survive a restart");
    let _ = std::fs::remove_file(sandbox.root.join("goal-control").join("release"));
    let (rebusy_session, _, _, mut rebusy_events) = c
        .start_stage_session_stream(
            rebusy.clone(),
            Stage::General,
            "E2E_HOLD".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start rebusy session");
    c.launch_and_converse(rebusy_session.id.clone())
        .await
        .expect("launch rebusy session");
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = rebusy_events.recv().await {
            if matches!(event, SessionEvent::Init { .. }) {
                return;
            }
        }
    })
    .await;
    open_pr(
        &gh.state,
        "rebusy",
        FakePr {
            state: "MERGED",
            merged_at: Some("2099-01-01T00:00:00Z"),
            ..ready(23)
        },
    );
    std::fs::write(sandbox.home.join("hold-archive"), "").expect("hold fastrestart script");
    open_pr(
        &gh.state,
        "fastrestart",
        FakePr {
            state: "MERGED",
            merged_at: Some("2099-01-01T00:00:00Z"),
            ..ready(28)
        },
    );
    c.set_foreground(true)
        .await
        .expect("focus for rebusy & fastrestart");
    c.fetch_workstream_remote(rebusy.clone())
        .await
        .expect("kick rebusy merged PR");
    c.fetch_workstream_remote(fastrestart.clone())
        .await
        .expect("kick fastrestart merged PR");
    let fastrestart_entered =
        eventually(IO, || sandbox.home.join("archive-entered").exists()).await;
    let rebusy_stayed_before_restart = !is_archived(&c, &rebusy).await;
    let fastrestart_stayed_before_restart = !is_archived(&c, &fastrestart).await;
    drop(waiter_events);
    drop(rebusy_events);
    let release_after_stop = sandbox.home.join("release-archive");
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = std::fs::write(&release_after_stop, "");
    });
    server.shutdown(&c).await;
    let _ = releaser.await;
    let _ = std::fs::remove_file(sandbox.home.join("hold-archive"));
    let _ = std::fs::remove_file(sandbox.home.join("archive-entered"));
    let _ = std::fs::remove_file(sandbox.home.join("release-archive"));

    open_pr(
        &gh.state,
        "oldoff",
        FakePr {
            state: "MERGED",
            merged_at: Some("2020-01-01T00:00:00Z"),
            ..ready(20)
        },
    );
    open_pr(
        &gh.state,
        "newoff",
        FakePr {
            state: "MERGED",
            merged_at: Some("2099-01-01T00:00:00Z"),
            ..ready(24)
        },
    );

    let server = Server::start(&sandbox).await;
    let c = server.client();
    c.set_foreground(true).await.expect("focus after restart");
    let rebusy_archived_after_restart = wait_archived(&c, &rebusy).await;
    let fastrestart_archived_after_restart = wait_archived(&c, &fastrestart).await;
    let newoff_archived_after_restart = wait_archived(&c, &newoff).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let oldoff_kept = !is_archived(&c, &oldoff).await;
    j.guard(
        "rebusy, fastrestart, and newoff archive after restart while oldoff merged before enabling stays active",
        fastrestart_entered
            && rebusy_stayed_before_restart
            && fastrestart_stayed_before_restart
            && rebusy_archived_after_restart
            && fastrestart_archived_after_restart
            && newoff_archived_after_restart
            && oldoff_kept,
        json!({
            "fastrestartEntered": fastrestart_entered,
            "rebusyStayedBeforeRestart": rebusy_stayed_before_restart,
            "fastrestartStayedBeforeRestart": fastrestart_stayed_before_restart,
            "rebusyArchivedAfterRestart": rebusy_archived_after_restart,
            "fastrestartArchivedAfterRestart": fastrestart_archived_after_restart,
            "newoffArchivedAfterRestart": newoff_archived_after_restart,
            "oldoffKept": oldoff_kept,
        }),
    );
    server.shutdown(&c).await;
    j.finish();
}

const LINK_RACES: u32 = 12;

async fn archived(c: &RpcClient, id: &str) -> bool {
    c.list_archived_workstreams()
        .await
        .unwrap_or_default()
        .iter()
        .any(|a| a.item.id == id)
}

async fn recorded(c: &RpcClient, project: &str, id: &str) -> Value {
    c.list_workstreams(project.to_string(), false)
        .await
        .unwrap_or_default()
        .iter()
        .find(|w| w.item.id == id)
        .map_or(Value::Null, |w| json!(w.item.observed_pr))
}

async fn kicked_until(c: &RpcClient, project: &str, id: &str, want: &Value) -> Value {
    let deadline = tokio::time::Instant::now() + IO;
    loop {
        let seen = recorded(c, project, id).await;
        if seen == *want || archived(c, id).await || tokio::time::Instant::now() >= deadline {
            return seen;
        }
        let _ = c.fetch_workstream_remote(id.to_string()).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn stays(c: &RpcClient, id: &str) -> bool {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !archived(c, id).await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_err()
}

async fn leaves(c: &RpcClient, id: &str) -> bool {
    tokio::time::timeout(IO, async {
        while !archived(c, id).await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok()
}

fn merged_later(number: u32) -> FakePr {
    FakePr {
        state: "MERGED",
        merged_at: Some("2099-01-01T00:00:00Z"),
        ..ready(number)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_line_links_never_archive() {
    let mut sandbox = Sandbox::new();
    let hold = if cfg!(windows) {
        r#"[scripts]
archive = 'if (Test-Path -LiteralPath "$env:HOME/hold-archive") { New-Item -ItemType File -Force -Path "$env:HOME/archive-entered" | Out-Null; while (-not (Test-Path -LiteralPath "$env:HOME/release-archive")) { Start-Sleep -Milliseconds 100 } }'
"#
    } else {
        r#"[scripts]
archive = 'if [ -f "$HOME/hold-archive" ]; then : > "$HOME/archive-entered"; while [ ! -f "$HOME/release-archive" ]; do sleep 0.1; done; fi'
"#
    };
    let gh = stage(
        &mut sandbox,
        &[
            ("README.md", "# demo\n"),
            (".hyprlayer/settings.toml", hold),
        ],
    );
    let mut j = Journey::new("merge_line_links_never_archive", &sandbox);
    for branch in [
        "raced",
        "unlinked",
        "relinked",
        "restored",
        "followed",
        "old-merged",
    ] {
        gh.push(&sandbox, branch, "main", &[(branch, "work\n")]);
    }
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &gh.repo).await;
    let mut settings = c.get_app_settings().await.expect("get_app_settings");
    settings.git.archive_on_merge = true;
    c.set_app_settings(settings)
        .await
        .expect("enable archive_on_merge");

    j.step("linking merged pull requests while the watcher ticks without a pause");
    let raced = workstream(&mut j, &c, &project, "raced").await;
    let ticking = server.client();
    let ticks = tokio::spawn(async move {
        while ticking.set_foreground(true).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
    let mut linked = 0;
    for number in 100..100 + LINK_RACES {
        fake_gh::set_pr(
            &gh.state,
            &number.to_string(),
            &FakePr {
                head: Some("raced"),
                ..merged_later(number)
            },
        );
        if c.attach_workstream_pr(raced.clone(), number).await.is_err() {
            break;
        }
        linked += 1;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    ticks.abort();
    let kept = stays(&c, &raced).await;
    j.guard(
        "a workstream stays active however often a merged pull request is linked",
        linked == LINK_RACES && kept,
        json!({ "linkedAll": linked == LINK_RACES, "kept": kept }),
    );

    j.step("unlinking goes back to the branch, whose pull request merged before");
    let unlinked = workstream(&mut j, &c, &project, "unlinked").await;
    let by_branch = FakePr {
        head: Some("unlinked"),
        ..merged_later(41)
    };
    fake_gh::set_pr(&gh.state, "41", &by_branch);
    c.attach_workstream_pr(unlinked.clone(), 41)
        .await
        .expect("link the merged PR");
    let kept_linked = stays(&c, &unlinked).await;
    fake_gh::set_pr(&gh.state, "unlinked", &by_branch);
    c.detach_workstream_pr(unlinked.clone())
        .await
        .expect("unlink the merged PR");
    let found = kicked_until(
        &c,
        &project,
        &unlinked,
        &json!({ "number": 41, "state": "merged" }),
    )
    .await;
    let kept = stays(&c, &unlinked).await;
    j.guard(
        "the branch's merged pull request shows again, and the workstream stays active",
        kept_linked && kept && found == json!({ "number": 41, "state": "merged" }),
        json!({ "keptLinked": kept_linked, "found": found, "kept": kept }),
    );

    j.step("another pull request is linked while the archive script of the merged one runs");
    open_pr(&gh.state, "relinked", ready(42));
    let relinked = workstream(&mut j, &c, &project, "relinked").await;
    let open = json!({ "number": 42, "state": "open" });
    let was_open = kicked_until(&c, &project, &relinked, &open).await == open;
    std::fs::write(sandbox.home.join("hold-archive"), "").expect("hold the archive script");
    open_pr(&gh.state, "relinked", merged_later(42));
    c.fetch_workstream_remote(relinked.clone())
        .await
        .expect("see the merge");
    let entered = eventually(IO, || sandbox.home.join("archive-entered").exists()).await;
    fake_gh::set_pr(&gh.state, "43", &ready(43));
    c.attach_workstream_pr(relinked.clone(), 43)
        .await
        .expect("link another PR");
    std::fs::remove_file(sandbox.home.join("hold-archive")).expect("let later scripts pass");
    std::fs::write(sandbox.home.join("release-archive"), "").expect("end the archive script");
    let kept = stays(&c, &relinked).await;
    let follows = recorded(&c, &project, &relinked).await;
    j.guard(
        "the archive stops, and the workstream follows the open pull request",
        was_open && entered && kept && follows == json!({ "number": 43, "state": "open" }),
        json!({ "wasOpen": was_open, "entered": entered, "kept": kept, "follows": follows }),
    );
    fake_gh::set_pr(&gh.state, "43", &merged_later(43));
    c.fetch_workstream_remote(relinked.clone())
        .await
        .expect("see the second merge");
    let archives = leaves(&c, &relinked).await;
    j.guard(
        "once the pull request it follows merges, the workstream is archived",
        archives,
        json!({ "archived": archives }),
    );

    j.step("a workstream archived by hand is restored after its pull request merged");
    open_pr(&gh.state, "restored", ready(44));
    let restored = workstream(&mut j, &c, &project, "restored").await;
    let open = json!({ "number": 44, "state": "open" });
    let was_open = kicked_until(&c, &project, &restored, &open).await == open;
    c.archive_workstream(restored.clone(), true)
        .await
        .expect("archive by hand");
    open_pr(&gh.state, "restored", merged_later(44));
    c.restore_workstream(restored.clone(), None)
        .await
        .expect("restore");
    let found = kicked_until(
        &c,
        &project,
        &restored,
        &json!({ "number": 44, "state": "merged" }),
    )
    .await;
    let kept = stays(&c, &restored).await;
    j.guard(
        "the restored workstream shows the merge and stays active",
        was_open && kept && found == json!({ "number": 44, "state": "merged" }),
        json!({ "wasOpen": was_open, "found": found, "kept": kept }),
    );

    j.step("a linked pull request merges while the app follows it");
    let followed = workstream(&mut j, &c, &project, "followed").await;
    fake_gh::set_pr(
        &gh.state,
        "45",
        &FakePr {
            head: Some("followed"),
            ..ready(45)
        },
    );
    c.attach_workstream_pr(followed.clone(), 45)
        .await
        .expect("link the open PR");
    fake_gh::set_pr(
        &gh.state,
        "45",
        &FakePr {
            head: Some("followed"),
            ..merged_later(45)
        },
    );
    c.fetch_workstream_remote(followed.clone())
        .await
        .expect("see the merge");
    let archives = leaves(&c, &followed).await;
    j.guard(
        "the workstream is archived",
        archives,
        json!({ "archived": archives }),
    );

    j.step("switching to an already-merged branch and picking a stage before its first lookup");
    let switched_view = j
        .call(
            &c,
            Request::CreateWorkstream {
                project_path: project.clone(),
                title: "Switched".into(),
                base: None,
                mode: WorktreeMode::Isolated,
                branch: None,
                branch_prefix: None,
            },
        )
        .await
        .expect("create isolated workstream");
    let switched = text(&switched_view, "/item/id");
    let switched_branch = text(&switched_view, "/item/branch");
    let tree = PathBuf::from(text(&switched_view, "/item/worktreePath"));
    j.alias(&switched, "$WS_SWITCHED");
    fake_gh::set_pr(&gh.state, &switched_branch, &ready(46));
    let open = json!({ "number": 46, "state": "open" });
    let was_open = kicked_until(&c, &project, &switched, &open).await == open;
    c.set_workstream_stage(switched.clone(), Stage::Ship)
        .await
        .expect("advance to ship");
    let old_merged = FakePr {
        head: Some("old-merged"),
        head_oid: Some(sandbox.git(&gh.repo, &["rev-parse", "origin/old-merged"])),
        ..merged_later(47)
    };
    let gh_fail = gh.state.join("FAIL");
    std::fs::write(&gh_fail, "").expect("hold gh until stage is picked");
    fake_gh::set_pr(&gh.state, "old-merged", &old_merged);
    sandbox.git(&tree, &["switch", "-q", "old-merged"]);
    c.set_workstream_stage(switched.clone(), Stage::Plan)
        .await
        .expect("pick plan on switched branch");
    std::fs::remove_file(&gh_fail).expect("let gh answer");
    let found = kicked_until(
        &c,
        &project,
        &switched,
        &json!({ "number": 47, "state": "merged" }),
    )
    .await;
    let kept = stays(&c, &switched).await;
    let stage = c
        .list_workstreams(project.clone(), false)
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|w| w.item.id == switched)
        .map(|w| w.item.stage.as_str().to_string());
    j.guard(
        "the old merge shows on the row, the picked stage sticks, and the workstream stays active",
        was_open
            && kept
            && found == json!({ "number": 47, "state": "merged" })
            && stage.as_deref() == Some("plan"),
        json!({ "wasOpen": was_open, "found": found, "kept": kept, "stage": stage }),
    );
    server.shutdown(&c).await;
    j.finish();
}
