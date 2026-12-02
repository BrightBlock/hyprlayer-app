//! The aside's CI checks panel (`PrChecksPanel`) through the GPUI shell, against the stub `gh`:
//! the header's dot and count, each check's glyph and link, the merge conflict and review rows,
//! collapsing, and the panel hiding for a PR that isn't open. Needs `--features gpui`.
#![cfg(unix)] // windows: the stub's checks are POSIX shell

use std::path::Path;
use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::fake_gh::{self, set_pr, FakePr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Value};
use hyprlayer_e2e::{Sandbox, Server};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const PR_URL: &str = "https://github.com/e2e/demo/pull/7";
const BUILD_URL: &str = "https://ci.example/run/1";

fn run(name: &str, status: &str, conclusion: Option<&str>, url: Option<&str>) -> Value {
    json!({
        "__typename": "CheckRun", "name": name, "status": status,
        "conclusion": conclusion, "startedAt": "2026-01-01T00:00:00Z", "detailsUrl": url,
        "checkSuite": { "workflowRun": { "event": "pull_request", "workflow": { "name": name } } },
    })
}

fn checks(dump: &Value) -> &Value {
    &dump["shell"]["changes"]["checks"]
}

fn pr(state: &'static str, merge: &'static str, review: &'static str, runs: Vec<Value>) -> FakePr {
    FakePr {
        merge_state: merge,
        review_decision: review,
        checks: runs,
        head: Some("e2e/pr"),
        ..FakePr::new(7, state)
    }
}

/// Publishes PR #7 under its number and the branch, then re-attaches it so the panel re-reads.
fn publish(
    j: &mut Journey,
    io: &Io,
    client: &RpcClient,
    gh: &Path,
    ws: &str,
    branch: &str,
    pr: FakePr,
) {
    set_pr(gh, "7", &pr);
    set_pr(gh, branch, &pr);
    io.handle()
        .block_on(j.call(
            client,
            Request::AttachWorkstreamPr {
                id: ws.to_string(),
                pr_number: 7,
            },
        ))
        .expect("attach_workstream_pr");
}

fn browser_opens(dump: &Value) -> Vec<String> {
    dump["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["op"] == "openUrl")
        .filter_map(|e| e["url"].as_str().map(str::to_string))
        .collect()
}

fn names(dump: &Value) -> Vec<String> {
    checks(dump)["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["name"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn gpui_pr_checks() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let gh = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let mut j = Journey::new("gpui_pr_checks", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Check me"));
    let ws = text(&created, "/item/id");
    let branch = text(&created, "/item/branch");
    j.alias(&ws, "$WS");

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("with no PR the aside shows no checks panel");
    let (aside, d) = shell.wait(SETTLE, |d| painted(d, "changes-attach-pr"));
    j.guard(
        "no CI Checks header",
        aside && !painted(&d, "changes-checks"),
        json!({ "checks": checks(&d) }),
    );

    j.step("an open PR lists its checks under a header counting the failing and running ones");
    let runs = vec![
        run("build", "COMPLETED", Some("SUCCESS"), Some(BUILD_URL)),
        run("lint", "COMPLETED", Some("FAILURE"), None),
        run("test", "IN_PROGRESS", None, None),
        run("docs", "COMPLETED", Some("SKIPPED"), None),
        run("deploy", "COMPLETED", Some("CANCELLED"), None),
    ];
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr("OPEN", "CLEAN", "", runs),
    );
    let (listed, d) = shell.wait(SETTLE, |d| names(d).len() == 5);
    let status = io
        .handle()
        .block_on(client.workstream_pr_status(ws.clone()))
        .ok();
    let core: Vec<String> = match &status {
        Some(hyprlayer_core::pr::PrLookup::Found { pr }) => {
            pr.checks.list.iter().map(|c| c.name.clone()).collect()
        }
        _ => Vec::new(),
    };
    let glyph = |name: &str| {
        checks(&d)["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["name"] == name)
            .map(|r| r["bucket"].clone())
    };
    j.guard(
        "the header reads failing, 1 failing · 1 running; the rows follow the PR's order",
        listed
            && painted(&d, "changes-checks")
            && checks(&d)["state"] == "failing"
            && checks(&d)["count"] == "1 failing · 1 running"
            && checks(&d)["open"] == true
            && names(&d) == core
            && glyph("build") == Some(json!("pass"))
            && glyph("lint") == Some(json!("fail"))
            && glyph("test") == Some(json!("pending"))
            && glyph("docs") == Some(json!("skipping"))
            && glyph("deploy") == Some(json!("cancel")),
        json!({ "checks": checks(&d), "core": core }),
    );

    j.step("a check with a link opens it in the browser; one without does nothing");
    let at = |name: &str| names(&d).iter().position(|n| n == name).unwrap_or(99);
    shell.click(&format!("changes-checks:{}", at("lint")));
    shell.click(&format!("changes-checks:{}", at("build")));
    let (opened, d2) = shell.wait(SETTLE, |d| !browser_opens(d).is_empty());
    j.guard(
        "only build's link opens",
        opened && browser_opens(&d2) == [BUILD_URL],
        json!({ "opened": browser_opens(&d2) }),
    );

    j.step("the header folds the list and unfolds it");
    shell.click("changes-checks");
    let (folded, d) = shell.wait(SETTLE, |d| checks(d)["open"] == false);
    let hidden = !painted(&d, "changes-checks:0");
    shell.click("changes-checks");
    let (unfolded, d) = shell.wait(SETTLE, |d| painted(d, "changes-checks:0"));
    j.guard(
        "the rows hide and come back",
        folded && hidden && unfolded && checks(&d)["open"] == true,
        json!({ "folded": folded, "hidden": hidden, "unfolded": unfolded }),
    );

    j.step("a merge conflict leads the list, turns the header failing, and links to the PR");
    let passing = vec![run("build", "COMPLETED", Some("SUCCESS"), Some(BUILD_URL))];
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr("OPEN", "DIRTY", "", passing.clone()),
    );
    let (conflict, d) = shell.wait(SETTLE, |d| painted(d, "changes-checks-conflict"));
    shell.click("changes-checks-conflict");
    let (linked, d2) = shell.wait(SETTLE, |d| browser_opens(d).len() == 2);
    j.guard(
        "Merge conflict shows, the header reads conflict, and the row opens the PR",
        conflict
            && checks(&d)["state"] == "failing"
            && checks(&d)["count"] == "conflict"
            && linked
            && browser_opens(&d2).last().map(String::as_str) == Some(PR_URL),
        json!({ "checks": checks(&d), "opened": browser_opens(&d2) }),
    );

    j.step("a required review over passing checks shows its row, and the header waits on review");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr("OPEN", "BLOCKED", "REVIEW_REQUIRED", passing.clone()),
    );
    let (review, d) = shell.wait(SETTLE, |d| checks(d)["review"] == "Review required");
    j.guard(
        "Review required, header pending, count review",
        review
            && painted(&d, "changes-checks-review")
            && !painted(&d, "changes-checks-conflict")
            && checks(&d)["state"] == "pending"
            && checks(&d)["count"] == "review",
        json!({ "checks": checks(&d) }),
    );

    j.step("requested changes name themselves");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr("OPEN", "BLOCKED", "CHANGES_REQUESTED", passing.clone()),
    );
    let (changes, d) = shell.wait(SETTLE, |d| checks(d)["review"] == "Changes requested");
    j.guard(
        "Changes requested",
        changes,
        json!({ "checks": checks(&d) }),
    );

    j.step("an open PR with no checks yet has a header that doesn't fold");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr("OPEN", "CLEAN", "", vec![]),
    );
    let (empty, d) = shell.wait(SETTLE, |d| checks(d)["count"] == "none yet");
    shell.click("changes-checks");
    let d2 = shell.dump();
    j.guard(
        "none yet, state none, no rows, and the click changes nothing",
        empty
            && checks(&d)["state"] == "none"
            && names(&d).is_empty()
            && checks(&d2)["count"] == "none yet"
            && checks(&d2)["open"] == false,
        json!({ "checks": checks(&d2) }),
    );

    j.step("with the scripts dock on the right, CI Checks sits under the dock");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr("OPEN", "CLEAN", "", passing.clone()),
    );
    let (listed, _) = shell.wait(SETTLE, |d| names(d).len() == 1);
    shell.chord("terminal.open");
    shell.wait(SETTLE, |d| painted(d, "scripts-dock:position"));
    shell.click("scripts-dock:position");
    let (docked, d) = shell.wait(SETTLE, |d| {
        d["shell"]["scripts"]["position"] == "right" && painted(d, "scripts-aside")
    });
    let (dock, header, aside) = (
        shell.bounds_of("scripts-dock"),
        shell.bounds_of("changes-checks"),
        shell.bounds_of("scripts-aside"),
    );
    let order = dock.zip(header).zip(aside).map(|((dock, header), aside)| {
        json!({
            "belowDock": header.top() >= dock.bottom(),
            "inAside": header.left() >= aside.left() && header.bottom() <= aside.bottom(),
        })
    });
    j.guard(
        "the dock, then CI Checks, at the aside's foot",
        listed
            && docked
            && order == Some(json!({ "belowDock": true, "inAside": true }))
            && painted(&d, "changes-checks"),
        json!({ "order": order }),
    );

    j.step("a merged PR hides the panel");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr("MERGED", "CLEAN", "", passing),
    );
    let (gone, d) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["state"] == "merged" && !painted(d, "changes-checks")
    });
    j.guard("no CI Checks header", gone, json!({ "checks": checks(&d) }));

    shell.quit();
    drop(server);
    j.finish();
}
