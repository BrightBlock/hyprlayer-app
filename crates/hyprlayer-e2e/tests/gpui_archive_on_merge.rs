//! Settings › Git › Archive on merge through the GPUI shell, against the stub `gh`: the shown
//! workstream archives once its PR merges, an open PR or a workstream not shown stays, and a
//! second archive from another client is harmless. Needs `--features gpui`.
#![cfg(unix)] // windows: the stub's checks are POSIX shell

use std::path::Path;
use std::time::Duration;

use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::fake_gh::{self, set_pr, FakePr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);

fn listed(dump: &Value, id: &str) -> bool {
    dump["lists"]["workstreams"]
        .as_array()
        .is_some_and(|l| l.iter().any(|r| r["key"].as_str() == Some(id)))
}

/// Publishes `number` in `state` under its number and the branch, then (re-)attaches it so every
/// client re-reads.
#[allow(clippy::too_many_arguments)] // the scenario's handles, each needed for one publish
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
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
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

    j.step("the shown workstream's PR merges, and it archives");
    publish(&mut j, &io, &client, &gh, &ws, &branch, 7, "MERGED");
    let (gone, d) = shell.wait(SETTLE, |d| !listed(d, &ws) && page(d) != "workstream");
    j.guard(
        "it leaves the list and the shell leaves its page for the project",
        gone && page(&d) == "board" && archived(&io, &client, &ws) == 1,
        json!({ "page": page(&d), "listed": listed(&d, &ws) }),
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
