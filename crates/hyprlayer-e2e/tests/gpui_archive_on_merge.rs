//! Settings › Git › Archive on merge through the GPUI shell, against the stub `gh`: the shown
//! workstream archives once its PR merges, an open PR or a workstream not shown stays, a failed
//! archive is tried again on the next read of the PR, and a second archive from another client is
//! harmless. Needs `--features gpui`.

use std::path::{Path, PathBuf};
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
    publish_with_head(j, io, client, gh, ws, branch, number, state, None);
}

// WHY: the scenario's handles are each needed for one publish
#[expect(clippy::too_many_arguments)]
fn publish_with_head(
    j: &mut Journey,
    io: &Io,
    client: &RpcClient,
    gh: &Path,
    ws: &str,
    branch: &str,
    number: u32,
    state: &'static str,
    head_oid: Option<String>,
) {
    let pr = FakePr {
        merge_state: "CLEAN",
        head_oid,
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

fn draft_text(d: &Value) -> String {
    d["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .find(|t| t["view"]["unstarted"] == true)
        .and_then(|t| t["view"]["composer"]["text"].as_str())
        .unwrap_or_default()
        .to_string()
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
    let pre = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Merged before",
    ));
    let (pre_ws, pre_branch) = (text(&pre, "/item/id"), text(&pre, "/item/branch"));
    j.alias(&pre_ws, "$PRE");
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
    let dirty = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Dirty worktree",
    ));
    let (dirty_ws, dirty_branch, dirty_wt) = (
        text(&dirty, "/item/id"),
        text(&dirty, "/item/branch"),
        PathBuf::from(text(&dirty, "/item/worktreePath")),
    );
    j.alias(&dirty_ws, "$DIRTY");
    std::fs::write(dirty_wt.join("wip.txt"), "uncommitted\n").expect("write uncommitted file");
    let ahead = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Ahead commit"));
    let (ahead_ws, ahead_branch, ahead_wt) = (
        text(&ahead, "/item/id"),
        text(&ahead, "/item/branch"),
        PathBuf::from(text(&ahead, "/item/worktreePath")),
    );
    j.alias(&ahead_ws, "$AHEAD");
    let ahead_merged_oid = sandbox.git(&ahead_wt, &["rev-parse", "HEAD"]);
    std::fs::write(ahead_wt.join("extra.txt"), "extra commit\n").expect("write extra file");
    sandbox.git(&ahead_wt, &["add", "extra.txt"]);
    sandbox.git(
        &ahead_wt,
        &["commit", "--quiet", "-m", "unmerged local work"],
    );
    let failing = io.handle().block_on(create_workstream(
        &mut j,
        &client,
        &project,
        "Failing archive",
    ));
    let (failing_ws, failing_branch) = (text(&failing, "/item/id"), text(&failing, "/item/branch"));
    j.alias(&failing_ws, "$FAILING");

    j.step("turning Archive on merge on does not sweep a workstream already merged");
    publish(&mut j, &io, &client, &gh, &pre_ws, &pre_branch, 6, "MERGED");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));
    let (pre_observed, _) = shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.list_workstreams(project.clone(), false))
            .unwrap_or_default()
            .iter()
            .any(|w| {
                w.item.id == pre_ws
                    && w.item.observed_pr.is_some_and(|p| {
                        p.number == 6 && p.state == hyprlayer_core::pr::PrState::Merged
                    })
            })
    });
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        settings.git.archive_on_merge = true;
        client
            .set_app_settings(settings)
            .await
            .expect("set_app_settings");
    });
    shell.click(&row);
    let (_, d_pre) = shell.wait(Duration::from_secs(3), |_| false);
    j.guard(
        "the workstream merged before the setting turned on stays active",
        pre_observed && listed(&d_pre, &pre_ws) && archived(&io, &client, &pre_ws) == 0,
        json!({ "preObserved": pre_observed, "listed": listed(&d_pre, &pre_ws), "archived": archived(&io, &client, &pre_ws) }),
    );

    j.step("an open PR on the shown workstream leaves it alone");
    publish(&mut j, &io, &client, &gh, &ws, &branch, 7, "OPEN");
    let (read, d) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["number"] == 7 && d["shell"]["changes"]["pr"]["state"] == "open"
    });
    shell.wait(SETTLE, |d| painted(d, "composer:input"));
    shell.fill("composer:input", "keep this draft");
    let draft_typed = draft_text(&shell.dump()) == "keep this draft";
    j.guard(
        "the panel reads PR #7 open, and the workstream stays shown and listed with its draft",
        read && page(&d) == "workstream" && listed(&d, &ws) && draft_typed,
        json!({ "pr": d["shell"]["changes"]["pr"]["state"], "page": page(&d), "draftTyped": draft_typed }),
    );

    j.step(
        "a merged PR on a workstream not shown archives it while leaving the open workstream alone",
    );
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
    let (other_gone, d_other) = shell.wait(SETTLE, |d| !listed(d, &other_ws));
    let draft_kept_on_other_archive = draft_text(&d_other) == "keep this draft";
    j.guard(
        "the unshown workstream archives and leaves the sidebar, while the shown workstream and its draft stay",
        other_gone
            && archived(&io, &client, &other_ws) == 1
            && listed(&d_other, &ws)
            && page(&d_other) == "workstream"
            && draft_kept_on_other_archive,
        json!({
            "otherGone": other_gone,
            "otherArchived": archived(&io, &client, &other_ws),
            "shownPage": page(&d_other),
            "draftKept": draft_kept_on_other_archive,
        }),
    );

    j.step("uncommitted changes or commits not in the merged PR prevent auto-archive");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &dirty_ws,
        &dirty_branch,
        9,
        "MERGED",
    );
    publish_with_head(
        &mut j,
        &io,
        &client,
        &gh,
        &ahead_ws,
        &ahead_branch,
        10,
        "MERGED",
        Some(ahead_merged_oid),
    );
    let (_, d_kept) = shell.wait(Duration::from_secs(4), |_| false);
    j.guard(
        "both dirty and unmerged-commit workstreams stay active",
        listed(&d_kept, &dirty_ws)
            && archived(&io, &client, &dirty_ws) == 0
            && listed(&d_kept, &ahead_ws)
            && archived(&io, &client, &ahead_ws) == 0,
        json!({
            "dirtyListed": listed(&d_kept, &dirty_ws),
            "aheadListed": listed(&d_kept, &ahead_ws),
        }),
    );

    j.step("a failing archive tries once and does not loop on subsequent polls");
    let runs_before_fail = runs(&sandbox.home);
    let fail = sandbox.home.join("archive-fail");
    std::fs::write(&fail, "").expect("fail the archive script");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &failing_ws,
        &failing_branch,
        12,
        "MERGED",
    );
    let (tried, _) = shell.wait(SETTLE, |_| runs(&sandbox.home) > runs_before_fail);
    let failed_runs = runs(&sandbox.home);
    let (_, d_fail) = shell.wait(Duration::from_secs(5), |_| false);
    let no_retry_loop = runs(&sandbox.home) == failed_runs && failed_runs == runs_before_fail + 1;
    std::fs::remove_file(&fail).expect("let the archive script pass");
    j.guard(
        "the failing archive runs once, does not loop, and leaves the workstream active",
        tried && no_retry_loop && listed(&d_fail, &failing_ws) && archived(&io, &client, &failing_ws) == 0,
        json!({ "tried": tried, "noRetryLoop": no_retry_loop, "listed": listed(&d_fail, &failing_ws) }),
    );

    j.step("when the shown workstream merges, it archives, the window moves to the board, and restoring keeps its draft");
    let runs_before_shown = runs(&sandbox.home);
    publish(&mut j, &io, &client, &gh, &ws, &branch, 7, "MERGED");
    let (gone, d) = shell.wait(SETTLE, |d| !listed(d, &ws) && page(d) != "workstream");
    let restored = io
        .handle()
        .block_on(client.restore_workstream(ws.clone(), None))
        .is_ok();
    let (relisted, _) = shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "composer:input"));
    let restored_draft = draft_text(&shell.dump());
    let draft_restored = restored_draft == "keep this draft";
    j.guard(
        "the shown workstream archives once, the window leaves for the board, and restoring preserves its draft",
        gone
            && page(&d) == "board"
            && archived(&io, &client, &ws) == 0
            && restored
            && relisted
            && draft_restored
            && runs(&sandbox.home) == runs_before_shown + 1,
        json!({
            "page": page(&d),
            "listedBeforeRestore": listed(&d, &ws),
            "once": runs(&sandbox.home) == runs_before_shown + 1,
            "restored": restored,
            "draftRestored": draft_restored,
            "draftText": restored_draft,
        }),
    );

    j.step("another client archiving an already-archived workstream is harmless");
    let again = io.handle().block_on(j.call(
        &client,
        Request::ArchiveWorkstream {
            id: other_ws.clone(),
            skip_scripts: false,
        },
    ));
    j.guard(
        "the second archive succeeds and the workstream is archived once",
        again.is_ok() && archived(&io, &client, &other_ws) == 1,
        json!({ "ok": again.is_ok(), "archived": archived(&io, &client, &other_ws) }),
    );
    shell.quit();
    drop(server);
    j.finish();
}
