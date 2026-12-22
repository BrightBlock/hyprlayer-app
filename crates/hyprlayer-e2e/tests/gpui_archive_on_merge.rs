//! Settings › Git › Archive on merge through the GPUI shell, against the stub `gh`: the shown
//! workstream archives once its PR merges, an open PR or a workstream not shown stays, a failed
//! archive is tried again on the next read of the PR, and a second archive from another client is
//! harmless. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, page, painted};
use hyprlayer_e2e::fake_gh::{self, FakePr, set_pr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);

/// Logs each run to `$HOME/archive-runs`, and fails while `$HOME/archive-fail` exists.
const SETTINGS: &str = if cfg!(windows) {
    r#"[scripts]
archive = 'Add-Content -LiteralPath "$env:HOME/archive-runs" run; if (Test-Path -LiteralPath "$env:HOME/archive-fail") { exit 1 }'
"#
} else {
    r#"[scripts]
archive = 'echo run >> "$HOME/archive-runs"; [ ! -f "$HOME/archive-fail" ]'
"#
};

fn runs(home: &Path) -> usize {
    std::fs::read_to_string(home.join("archive-runs"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn listed(dump: &Value, id: &str) -> bool {
    dump["lists"]["workstreams"]
        .as_array()
        .is_some_and(|l| l.iter().any(|r| r["key"].as_str() == Some(id)))
}

/// Publishes `number` in `state` under its number and the branch, then (re-)attaches it so every
/// client re-reads.
#[expect(clippy::too_many_arguments)] // the scenario's handles, each needed for one publish
fn publish(
    j: &mut Journey,
    io: &Io,
    client: &RpcClient,
    gh: &Path,
    ws: &str,
    branch: &str,
    number: u32,
    state: &'static str,
) {
    let pr = FakePr {
        merge_state: "CLEAN",
        ..FakePr::new(number, state)
    };
    set_pr(gh, &number.to_string(), &pr);
    set_pr(gh, branch, &pr);
    io.handle()
        .block_on(j.call(
            client,
            Request::AttachWorkstreamPr {
                id: ws.to_string(),
                pr_number: number,
            },
        ))
        .expect("attach_workstream_pr");
}

fn archived(io: &Io, client: &RpcClient, id: &str) -> usize {
    io.handle()
        .block_on(client.list_archived_workstreams())
        .unwrap_or_default()
        .iter()
        .filter(|a| a.item.id == id)
        .count()
}

#[test]
fn gpui_archive_on_merge() {
    let io = Io::start();
    let sandbox = hyprlayer_e2e::Sandbox::new();
    let gh = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let mut j = Journey::new("gpui_archive_on_merge", &sandbox);
    let repo = sandbox.fixture_repo(
        "demo",
        &[
            ("README.md", "# demo\n"),
            (".hyprlayer/settings.toml", SETTINGS),
        ],
    );
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let shown = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Merge me"));
    let (ws, branch) = (text(&shown, "/item/id"), text(&shown, "/item/branch"));
    j.alias(&ws, "$WS");
    let other = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Not shown"));
    let (other_ws, other_branch) = (text(&other, "/item/id"), text(&other, "/item/branch"));
    j.alias(&other_ws, "$OTHER");
    // On before the shell reads its settings: another client's save sends no event.
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        settings.git.archive_on_merge = true;
        client
            .set_app_settings(settings)
            .await
            .expect("set_app_settings");
    });

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);

    j.step("an open PR on the shown workstream leaves it alone");
    publish(&mut j, &io, &client, &gh, &ws, &branch, 7, "OPEN");
    let (read, d) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["number"] == 7 && d["shell"]["changes"]["pr"]["state"] == "open"
    });
    j.guard(
        "the panel reads PR #7 open, and the workstream stays shown and listed",
        read && page(&d) == "workstream" && listed(&d, &ws),
        json!({ "pr": d["shell"]["changes"]["pr"]["state"], "page": page(&d) }),
    );

    j.step("a merged PR on a workstream not shown leaves it alone");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &other_ws,
        &other_branch,
        8,
        "MERGED",
    );

    j.step("the shown workstream's PR merges while its archive script fails");
    let fail = sandbox.home.join("archive-fail");
    std::fs::write(&fail, "").expect("fail the archive script");
    publish(&mut j, &io, &client, &gh, &ws, &branch, 7, "MERGED");
    let (tried, _) = shell.wait(SETTLE, |_| runs(&sandbox.home) >= 1);
    // Each read of the PR that lands after a failure may try once more; nothing else does.
    let (_, d) = shell.wait(Duration::from_secs(3), |_| false);
    let failed = runs(&sandbox.home);
    let (_, d2) = shell.wait(Duration::from_secs(5), |_| false);
    let settled = runs(&sandbox.home) == failed;
    j.guard(
        "the failing archive stops trying, and the workstream stays listed and shown",
        tried && settled && listed(&d2, &ws) && page(&d) == "workstream",
        json!({ "settled": settled, "page": page(&d2) }),
    );

    j.step("the next read of the PR tries again, and it archives");
    std::fs::remove_file(&fail).expect("let the archive script pass");
    publish(&mut j, &io, &client, &gh, &ws, &branch, 7, "MERGED");
    let (gone, d) = shell.wait(SETTLE, |d| !listed(d, &ws) && page(d) != "workstream");
    j.guard(
        "one more archive runs, it leaves the list and the shell leaves its page for the project",
        gone && page(&d) == "board" && archived(&io, &client, &ws) == 1
            && runs(&sandbox.home) == failed + 1,
        json!({ "page": page(&d), "listed": listed(&d, &ws), "once": runs(&sandbox.home) == failed + 1 }),
    );
    j.guard(
        "the workstream not shown stays listed",
        listed(&d, &other_ws) && archived(&io, &client, &other_ws) == 0,
        json!({ "listed": listed(&d, &other_ws) }),
    );

    j.step("another client archiving it again is harmless");
    let again = io.handle().block_on(j.call(
        &client,
        Request::ArchiveWorkstream {
            id: ws.clone(),
            skip_scripts: false,
        },
    ));
    j.guard(
        "the second archive succeeds and the workstream is archived once",
        again.is_ok() && archived(&io, &client, &ws) == 1,
        json!({ "ok": again.is_ok(), "archived": archived(&io, &client, &ws) }),
    );
    shell.quit();
    drop(server);
    j.finish();
}
