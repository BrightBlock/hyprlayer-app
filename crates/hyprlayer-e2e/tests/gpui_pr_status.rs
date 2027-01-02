//! The Changes panel's PR bar (`PrStatusBar`) through the GPUI shell, against the stub `gh` and
//! `goal_stub`'s claude: Fix CI, Address comments, Merge and its methods, Auto-merge, the reason
//! under a disabled Merge, a failed merge, Archive once merged, and Fix CI in a claude-code agent
//! tab with the CLI default. Needs `--features gpui`.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use hyprlayer_core::pipeline::{self, ActionPromptBodies};
use hyprlayer_core::pr::PrLookup;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::features::session::tab::SessionTab;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::state::merge_line::TestMergeState;
use hyprlayer_e2e::agent_stub::{
    PTY_CLAUDE, delivered, install, launch_log, lines, set_engine, update_settings,
};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::fake_gh::{self, FakePr, set_pr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const FIX_CI: &str = "CI checks are failing on PR #7.";
const ADDRESS: &str = "Address the review feedback on PR #7.";

fn run(status: &str, conclusion: Option<&str>) -> Value {
    json!({
        "__typename": "CheckRun", "name": "ci", "status": status,
        "conclusion": conclusion, "startedAt": "2026-01-01T00:00:00Z",
        "checkSuite": { "workflowRun": { "event": "pull_request", "workflow": { "name": "ci" } } },
    })
}

fn bar(dump: &Value) -> &Value {
    &dump["shell"]["changes"]["pr"]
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

fn pr(checks: Vec<Value>, review: &'static str) -> FakePr {
    FakePr {
        merge_state: "CLEAN",
        review_decision: review,
        checks,
        head: Some("e2e/pr"),
        ..FakePr::new(7, "OPEN")
    }
}

/// The text of each user message the stub read from stdin, in order.
fn user_lines(sandbox: &Sandbox, session_id: &str) -> Vec<String> {
    std::fs::read_to_string(
        sandbox
            .root
            .join("goal-control")
            .join(session_id)
            .join("stdin.log"),
    )
    .unwrap_or_default()
    .lines()
    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    .filter(|line| line["type"] == "user")
    .filter_map(|line| line["message"]["content"].as_str().map(str::to_string))
    .collect()
}

fn picture(shell: &mut Shell) -> Value {
    let d = shell.dump();
    let ids: Vec<String> = (d["painted"].as_array().into_iter().flatten())
        .filter_map(|id| id.as_str())
        .filter(|id| !id.starts_with("workstreams:") && !id.starts_with("rail-"))
        .map(str::to_string)
        .collect();
    let places: serde_json::Map<String, Value> = (ids.into_iter())
        .filter_map(|id| {
            let b = shell.bounds_of(&id)?;
            let at = [b.left(), b.top(), b.right(), b.bottom()].map(|p| f32::from(p).round());
            Some((id, json!(at)))
        })
        .collect();
    json!({ "places": places, "sidebar": d["shell"]["changes"], "keyboard": { "inBox": typing(shell) } })
}

fn typing(shell: &mut Shell) -> bool {
    shell.nav(|nav, window, cx| {
        nav.active_view()
            .and_then(|view| SessionTab::of(&view))
            .and_then(|tab| tab.read(cx).composer(cx))
            .is_some_and(|composer| composer.read(cx).input_focused(window, cx))
    })
}

fn press(shell: &mut Shell, id: &str) -> bool {
    let at = shell.bounds_of(id).expect("the row is painted").center();
    let mut boxed = Vec::new();
    shell.drag_through(at, &[], |shell| boxed.push(typing(shell)));
    boxed.first() == Some(&false)
}

fn at_rest(shell: &mut Shell) -> Value {
    let mut last = Value::Null;
    let mut same = 0;
    shell.wait(SETTLE, |_| true);
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(20));
        shell.advance_clock(Duration::from_millis(20));
        shell.next_frames(1);
        let now = picture(shell);
        same = if now == last { same + 1 } else { 0 };
        last = now;
        if same == 10 {
            break;
        }
    }
    last
}

fn differs(a: &Value, b: &Value) -> Vec<String> {
    let part = |name: &str| {
        let empty = serde_json::Map::new();
        let (a, b) = (
            a[name].as_object().unwrap_or(&empty).clone(),
            b[name].as_object().unwrap_or(&empty).clone(),
        );
        let keys: std::collections::BTreeSet<String> = a.keys().chain(b.keys()).cloned().collect();
        (keys.into_iter())
            .filter(|k| a.get(k) != b.get(k))
            .map(|k| format!("{name}:{k}"))
            .collect::<Vec<_>>()
    };
    [part("places"), part("sidebar"), part("keyboard")].concat()
}

fn frames(shell: &mut Shell, n: usize) -> Vec<Value> {
    (0..n)
        .map(|_| {
            let now = picture(shell);
            std::thread::sleep(Duration::from_millis(10));
            shell.advance_clock(Duration::from_millis(10));
            shell.next_frames(1);
            now
        })
        .collect()
}

fn sessions(io: &Io, client: &RpcClient, ws: &str, stage: Stage) -> Vec<String> {
    io.handle()
        .block_on(client.list_sessions(ws.to_string()))
        .unwrap_or_default()
        .into_iter()
        .filter(|s| s.stage == stage)
        .map(|s| s.id)
        .collect()
}

/// The key of the session tab any pane shows.
fn shown_tab(dump: &Value) -> Option<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()?
        .iter()
        .flat_map(|p| {
            let active = p["active"].clone();
            p["tabs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(move |t| t["id"] == active && t["kind"] == "session")
                .filter_map(|t| t["key"].as_str().map(str::to_string))
        })
        .next()
}

/// The tab any pane shows, if it is a terminal.
fn shown_terminal(dump: &Value) -> Value {
    (dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten())
    .flat_map(|p| {
        let active = p["active"].clone();
        (p["tabs"].as_array().into_iter().flatten())
            .filter(move |t| t["id"] == active && t["kind"] == "terminal")
            .cloned()
    })
    .next()
    .unwrap_or(Value::Null)
}

fn merges(gh: &Path) -> Vec<String> {
    std::fs::read_to_string(gh.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("pr merge "))
        .map(str::to_string)
        .collect()
}

fn set_automerge(io: &Io, client: &RpcClient, on: bool) {
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        settings.git.automerge = on;
        client
            .set_app_settings(settings)
            .await
            .expect("set_app_settings");
    });
}

#[test]
fn gpui_pr_status() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let gh = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let mut j = Journey::new("gpui_pr_status", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Ship me"));
    let ws = text(&created, "/item/id");
    let branch = text(&created, "/item/branch");
    j.alias(&ws, "$WS");
    let without = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "No PR yet"));
    let without_ws = text(&without, "/item/id");
    j.alias(&without_ws, "$WITHOUT");
    let edit = |created: &Value| {
        let worktree = text(created, "/item/worktreePath");
        std::fs::write(Path::new(&worktree).join("EDITED.md"), "edited\n").expect("edit");
    };
    edit(&without);
    let others: Vec<(String, String)> = [
        ("No PR, never opened", "$QUIET_ONE"),
        ("No PR either", "$QUIET_TWO"),
        ("Has PR 8", "$WITH_EIGHT"),
        ("Has PR 9", "$WITH_NINE"),
    ]
    .into_iter()
    .map(|(title, alias)| {
        let made = io
            .handle()
            .block_on(create_workstream(&mut j, &client, &project, title));
        let id = text(&made, "/item/id");
        j.alias(&id, alias);
        (id, text(&made, "/item/branch"))
    })
    .collect();
    let lookups = || {
        (others.iter())
            .map(|(_, branch)| fake_gh::calls(&gh, branch))
            .collect::<Vec<_>>()
    };
    let found = |client: &RpcClient, (id, _): &(String, String)| {
        let lookup = io
            .handle()
            .block_on(client.workstream_pr_status(id.clone()));
        matches!(lookup, Ok(PrLookup::Found { .. }))
    };
    let (eight, nine) = (&others[2], &others[3]);
    set_pr(&gh, &eight.1, &FakePr::new(8, "OPEN"));
    set_pr(&gh, &nine.1, &FakePr::new(9, "OPEN"));
    let seen = found(&client, eight) && found(&client, nine);
    let unanswerable = gh.join(format!("{}.json", nine.1.replace('/', "_")));
    std::fs::write(&unanswerable, "{").expect("break PR 9's answer");
    let polled = lookups();
    io.handle().block_on(server.shutdown(&client));
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let watched = io.handle().block_on(eventually(SETTLE, || {
        lookups().iter().zip(&polled).all(|(now, then)| now > then)
    }));
    std::thread::sleep(Duration::from_secs(1));
    let seen = seen && watched && found(&client, eight);
    // On before the shell reads its settings: another client's save sends no event.
    set_automerge(&io, &client, true);

    let before = lookups();
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row));

    j.step("a project with workstreams that have no PR is opened, and its connection drops and comes back");
    let asked = |since: &[usize]| {
        (lookups().iter().zip(since))
            .map(|(now, then)| now - then)
            .collect::<Vec<_>>()
    };
    shell.wait(Duration::from_secs(4), |_| false);
    let opened = asked(&before);
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.link().cut(false);
    let (back, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "connected");
    shell.wait(Duration::from_secs(4), |_| false);
    let restored = asked(&before);
    std::fs::remove_file(&unanswerable).expect("take PR 9 away");
    // WHY: the board's own card reads PR 9 again on each connection.
    let failed_again = restored[3] - opened[3] > 1;
    j.guard(
        "GitHub is asked for none without a PR or with one the server knows, and a PR it can't answer for is not asked about again for its sidebar",
        seen && lost && back && opened[..3] == [0, 0, 0] && restored[..3] == [0, 0, 0] && !failed_again,
        json!({
            "seen": seen, "lost": lost, "back": back, "opened": opened[..3], "restored": restored[..3],
            "failedAskedAgain": failed_again,
        }),
    );
    shell.click(&row);

    j.step("with no PR, the panel's Attach an existing PR… opens the attach dialog");
    let (linked, _) = shell.wait(SETTLE, |d| painted(d, "changes-attach-pr"));
    shell.click("changes-attach-pr");
    let (dialog, _) = shell.wait(SETTLE, |d| painted(d, "attach-pr-input"));
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "attach-pr-input"));
    j.guard(
        "the link opens the dialog, and Escape closes it",
        linked && dialog && closed,
        json!({ "linked": linked, "dialog": dialog }),
    );

    j.step(
        "a PR with failing checks offers Fix CI, and Merge stays disabled with its reason under it",
    );
    let failing = vec![run("COMPLETED", Some("FAILURE"))];
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr(failing.clone(), ""),
    );
    let (shown, d) = shell.wait(SETTLE, |d| {
        bar(d)["number"] == 7 && painted(d, "changes-pr-fix-ci")
    });
    let reason = "Fix the failing checks before merging";
    j.guard(
        "Fix CI shows, Address comments does not, and the reason sits under the disabled Merge",
        shown
            && !painted(&d, "changes-pr-address")
            && painted(&d, "changes-pr-merge")
            && bar(&d)["merge"]["can"] == false
            && bar(&d)["merge"]["label"] == "Merge"
            && bar(&d)["merge"]["reason"] == reason
            && painted(&d, "changes-pr-merge-reason"),
        json!({ "bar": bar(&d) }),
    );

    j.step("two workstreams, one with a PR and one without, are switched between with every answer held back");
    let without_row = format!("workstreams:{without_ws}");
    shell.click(&without_row);
    let (offered, _) = shell.wait(SETTLE, |d| {
        painted(d, "changes-ship") && painted(d, "changes-attach-pr")
    });
    at_rest(&mut shell);
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "changes-pr-fix-ci"));
    let with_pr = at_rest(&mut shell);
    shell.click(&without_row);
    shell.wait(SETTLE, |d| painted(d, "changes-ship"));
    let no_pr = at_rest(&mut shell);
    let unfocused = Rc::new(Cell::new(0));
    let counted = unfocused.clone();
    let _lost = shell.nav(move |_, window, cx| {
        cx.on_focus_lost(window, move |_, _, _| counted.set(counted.get() + 1))
    });
    let mut wrong = std::collections::BTreeSet::new();
    let mut pressed_out = 0;
    for _ in 0..3 {
        for (to, right) in [(&row, &with_pr), (&without_row, &no_pr)] {
            shell.link().stalled.store(true, Ordering::SeqCst);
            pressed_out += usize::from(press(&mut shell, to));
            let held = frames(&mut shell, 5);
            shell.link().stalled.store(false, Ordering::SeqCst);
            let landing = frames(&mut shell, 30);
            for frame in held.iter().chain(&landing) {
                wrong.extend(differs(frame, right));
            }
        }
    }
    for _ in 0..4 {
        for (to, right) in [(&row, &with_pr), (&without_row, &no_pr)] {
            shell.click(to);
            wrong.extend(differs(&picture(&mut shell), right));
        }
    }
    wrong.extend(differs(&at_rest(&mut shell), &no_pr));
    let keyboard_lost = unfocused.get();
    for (to, right) in [(&row, &with_pr), (&without_row, &no_pr)] {
        shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
        at_rest(&mut shell);
        shell.link().stalled.store(true, Ordering::SeqCst);
        shell.click(to);
        let held = frames(&mut shell, 5);
        shell.link().stalled.store(false, Ordering::SeqCst);
        for frame in held.iter().chain(&frames(&mut shell, 30)) {
            wrong.extend(
                differs(frame, right)
                    .into_iter()
                    .map(|d| format!("from the board: {d}")),
            );
        }
    }
    j.guard(
        "every frame draws the page as it was left, with that workstream's own PR, and the message box keeps the keyboard",
        offered && wrong.is_empty() && keyboard_lost + pressed_out == 0,
        json!({ "offered": offered, "wrong": wrong, "keyboardLost": keyboard_lost, "lostOnPress": pressed_out }),
    );

    j.step(
        "a new workstream with an edit is opened for the first time while GitHub hasn't answered",
    );
    let hold = gh.join(fake_gh::HOLD);
    std::fs::write(&hold, "").expect("hold gh");
    let fresh = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Never opened"));
    let fresh_ws = text(&fresh, "/item/id");
    j.alias(&fresh_ws, "$FRESH");
    edit(&fresh);
    let fresh_row = format!("workstreams:{fresh_ws}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &fresh_row));
    shell.link().stalled.store(true, Ordering::SeqCst);
    shell.click(&fresh_row);
    let first = shell.dump();
    let whole = ["composer:input", "status:model", "status:permission"]
        .into_iter()
        .filter(|id| !painted(&first, id))
        .collect::<Vec<_>>();
    let tab = (first["painted"].as_array().into_iter().flatten())
        .any(|id| id.as_str().is_some_and(|id| id.starts_with("tab:")));
    shell.link().stalled.store(false, Ordering::SeqCst);
    let (edited, _) = shell.wait(SETTLE, |d| painted(d, "changes-commit"));
    let before = shell.dump();
    let guessed = ["changes-ship", "changes-attach-pr"].map(|id| painted(&before, id));
    let foot = shell.bounds_of("changes-pane:changes");
    std::fs::remove_file(&hold).expect("let gh answer");
    let (answered, _) = shell.wait(SETTLE, |d| {
        painted(d, "changes-ship") && painted(d, "changes-attach-pr")
    });
    let still = foot.is_some() && shell.bounds_of("changes-pane:changes") == foot;
    j.guard(
        "its first frame has the tab, the message box and the model; Ship waits for GitHub, and nothing below it moves when it comes",
        listed && whole.is_empty() && tab && edited && guessed == [false, false] && answered && still,
        json!({
            "missingAtFirst": whole, "tab": tab, "edited": edited, "shipAndAttachBefore": guessed,
            "answered": answered, "still": still,
        }),
    );
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "changes-pr-fix-ci"));

    j.step("Fix CI with no live Ship session starts a Revise session with the instruction");
    shell.click("changes-pr-fix-ci");
    let (started, _) = shell.wait(SETTLE, |_| {
        sessions(&io, &client, &ws, Stage::Revise)
            .first()
            .is_some_and(|s| user_lines(&sandbox, s).iter().any(|l| l.contains(FIX_CI)))
    });
    let revise = sessions(&io, &client, &ws, Stage::Revise);
    j.guard(
        "one Revise session, fed the failing checks",
        started && revise.len() == 1,
        json!({ "revise": revise.len() }),
    );

    j.step("a second Fix CI goes to the live Revise session in the Ship tab");
    let first = revise.first().cloned().unwrap_or_default();
    let fed = |n: usize| {
        user_lines(&sandbox, &first)
            .iter()
            .filter(|l| l.contains(FIX_CI))
            .count()
            >= n
    };
    let (idle, _) = shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.list_sessions(ws.clone()))
            .unwrap_or_default()
            .iter()
            .any(|s| s.id == first && !s.working)
    });
    shell.click("changes-pr-fix-ci");
    let (again, d) = shell.wait(SETTLE, |_| fed(2));
    let revise = sessions(&io, &client, &ws, Stage::Revise);
    j.guard(
        "one Revise session still, fed twice, and its tab is shown",
        idle && again && revise.len() == 1 && shown_tab(&d) == Some(first.clone()),
        json!({ "revise": revise.len(), "fedTwice": again, "shown": shown_tab(&d).is_some() }),
    );

    j.step("Address comments hands the review feedback to the live Ship session");
    let (ship, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.clone(),
            Stage::Ship,
            String::new(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    io.handle()
        .block_on(j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: ship.id.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    let passing = vec![run("COMPLETED", Some("SUCCESS"))];
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr(passing.clone(), "CHANGES_REQUESTED"),
    );
    let idle = |io: &Io| {
        io.handle()
            .block_on(client.list_sessions(ws.clone()))
            .unwrap_or_default()
            .iter()
            .any(|s| s.id == ship.id && !s.working)
    };
    let (offered, d) = shell.wait(SETTLE, |d| painted(d, "changes-pr-address") && idle(&io));
    shell.click("changes-pr-address");
    let (sent, _) = shell.wait(SETTLE, |_| {
        user_lines(&sandbox, &ship.id)
            .iter()
            .any(|l| l.contains(ADDRESS))
    });
    j.guard(
        "Address comments shows instead of Fix CI, and the Ship session takes the feedback, starting nothing",
        offered
            && !painted(&d, "changes-pr-fix-ci")
            && bar(&d)["merge"]["reason"]
                == "A reviewer requested changes. Address them before merging"
            && sent
            && sessions(&io, &client, &ws, Stage::Revise).len() == 1,
        json!({ "bar": bar(&d), "sent": sent }),
    );

    j.step("with merge_line on and automerge on, running checks keep Merge wording instead of Auto-merge");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr(vec![run("IN_PROGRESS", None)], ""),
    );
    let (queued, d) = shell.wait(SETTLE, |d| {
        bar(d)["merge"]["can"] == true && bar(d)["merge"]["label"] == "Merge"
    });
    let reason_no_github = !bar(&d)["merge"]["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("GitHub");
    j.guard(
        "with merge_line on, the button reads Merge (not Auto-merge) with merge-line wording",
        queued
            && bar(&d)["merge"]["can"] == true
            && bar(&d)["merge"]["queues"] == false
            && bar(&d)["merge"]["label"] == "Merge"
            && reason_no_github
            && !painted(&d, "changes-pr-merge-reason"),
        json!({ "bar": bar(&d) }),
    );

    j.step("with merge_line on, Squash puts the PR in line and Take out of line removes it");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr(passing.clone(), ""),
    );
    let (ready_live, _) = shell.wait(SETTLE, |d| {
        bar(d)["merge"]["can"] == true && bar(d)["merge"]["label"] == "Merge"
    });
    shell.click("changes-pr-merge");
    let (live_menu, d_live_menu) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
    let live_methods: Vec<&str> = ["squash", "merge", "rebase"]
        .into_iter()
        .filter(|m| painted(&d_live_menu, &format!("changes-pr-merge:{m}")))
        .collect();
    shell.click("changes-pr-merge:squash");
    let (in_line, d_in_line) = shell.wait(SETTLE, |d| {
        bar(d)["merge"]["inLine"].is_string() && bar(d)["merge"]["label"] == "Queue 1"
    });
    shell.click("changes-pr-merge");
    let (has_take_out, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:take-out"));
    shell.click("changes-pr-merge:take-out");
    let (taken_out, _) = shell.wait(SETTLE, |d| {
        bar(d)["merge"]["inLine"].is_null() && bar(d)["merge"]["label"] == "Merge"
    });
    j.guard(
        "Squash joins the live merge line as Next to merge, and Take out of line restores Merge",
        ready_live
            && live_menu
            && live_methods == ["squash", "merge", "rebase"]
            && in_line
            && has_take_out
            && taken_out,
        json!({
            "methods": live_methods,
            "inLine": bar(&d_in_line)["merge"]["inLine"],
            "takenOut": taken_out,
        }),
    );

    shell.nav(|n, _, cx| {
        n.services.merge_lines.update(cx, |ml, cx| {
            ml.set_test_state(
                Some(TestMergeState {
                    enabled: false,
                    ..Default::default()
                }),
                cx,
            );
        });
    });

    j.step("with merge_line off and automerge on, running checks queue an Auto-merge and Behind disables Merge");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr(vec![run("IN_PROGRESS", None)], ""),
    );
    let (off_queued, d_off_q) = shell.wait(SETTLE, |d| bar(d)["merge"]["queues"] == true);
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        FakePr {
            merge_state: "BEHIND",
            ..pr(passing.clone(), "")
        },
    );
    let (behind_blocked, _) = shell.wait(SETTLE, |d| {
        bar(d)["merge"]["can"] == false
            && bar(d)["merge"]["reason"]
                .as_str()
                .is_some_and(|r| r.contains("behind"))
    });
    j.guard(
        "with merge_line off, Auto-merge and Behind keep today's rules",
        off_queued && bar(&d_off_q)["merge"]["label"] == "Auto-merge" && behind_blocked,
        json!({ "offLabel": bar(&d_off_q)["merge"]["label"], "behindBlocked": behind_blocked }),
    );

    j.step("a merge gh refuses shows its error until dismissed");
    publish(
        &mut j,
        &io,
        &client,
        &gh,
        &ws,
        &branch,
        pr(passing.clone(), ""),
    );
    let (ready, _) = shell.wait(SETTLE, |d| {
        bar(d)["merge"]["can"] == true && bar(d)["merge"]["label"] == "Merge"
    });
    std::fs::write(gh.join("FAIL"), "").expect("fail gh");
    shell.click("changes-pr-merge");
    let (menu, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
    shell.click("changes-pr-merge:squash");
    let (failed, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge-error"));
    std::fs::remove_file(gh.join("FAIL")).expect("let gh answer");
    shell.click("changes-pr-merge-dismiss");
    let (dismissed, d) = shell.wait(SETTLE, |d| !painted(d, "changes-pr-merge-error"));
    j.guard(
        "the error note shows under the bar and its dismiss clears it",
        ready && menu && failed && dismissed,
        json!({ "error": bar(&d)["error"] }),
    );

    j.step("Merge offers the three methods, and Squash merges the PR");
    shell.click("changes-pr-merge");
    let (menu, d) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
    let methods: Vec<&str> = ["squash", "merge", "rebase"]
        .into_iter()
        .filter(|m| painted(&d, &format!("changes-pr-merge:{m}")))
        .collect();
    shell.click("changes-pr-merge:squash");
    let (merged, d) = shell.wait(SETTLE, |d| painted(d, "changes-pr-archive"));
    let calls = merges(&gh);
    j.guard(
        "squash, merge and rebase are offered; gh merges with --squash; Archive replaces Merge",
        menu && methods == ["squash", "merge", "rebase"]
            && merged
            && calls.last().is_some_and(|c| c.contains("--squash"))
            && !painted(&d, "changes-pr-merge"),
        json!({ "methods": methods, "merged": merged, "state": bar(&d)["state"] }),
    );

    j.step("Archive on a merged PR opens the archive confirm");
    shell.click("changes-pr-archive");
    let (confirm, _) = shell.wait(SETTLE, |d| painted(d, "archive-confirm"));
    shell.key("escape");
    j.guard("the confirm opens", confirm, json!({}));

    j.step("the sessions end");
    let failures: Vec<String> = io.handle().block_on(async {
        let mut failures = Vec::new();
        for active in client.list_active_sessions().await.unwrap_or_default() {
            if let Err(e) = client.kill_session(active.session.id).await {
                failures.push(format!("kill_session: {}", e.code));
            }
        }
        failures
    });
    j.guard(
        "every session ends",
        failures.is_empty(),
        json!({ "failures": failures }),
    );

    j.step("with the CLI default, Fix CI opens a claude-code tab typing the instruction");
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    io.handle().block_on(async {
        set_engine(&mut j, &client, "claude-code", &pty_claude, &[]).await;
        update_settings(&mut j, &client, |s| s.multiplexer.enabled = true).await;
    });
    let (cli, _) = shell.wait(SETTLE, |d| d["shell"]["actionEngine"] == "claude-code");
    let failing = vec![run("COMPLETED", Some("FAILURE"))];
    publish(&mut j, &io, &client, &gh, &ws, &branch, pr(failing, ""));
    let (offered, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-fix-ci"));
    let revises = sessions(&io, &client, &ws, Stage::Revise).len();
    let clicked = shell.click("changes-pr-fix-ci");
    let (shown, d) = shell.wait(SETTLE, |d| {
        let tab = shown_terminal(d);
        tab["title"] == "Fix CI" && tab["view"]["terminalId"].is_string()
    });
    let tab = shown_terminal(&d);
    let terminal = tab["view"]["terminalId"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    j.alias(&terminal, "$CLI_FIX_CI");
    let instruction = format!(
        "{FIX_CI} Investigate the failures (`gh pr checks`, `gh run view --log-failed`), fix \
         them, then commit and push to this branch."
    );
    let base = text(&created, "/item/baseBranch");
    let bodies = ActionPromptBodies::default();
    let first = pipeline::pty_prompt(
        Stage::Revise,
        &instruction,
        &base,
        &bodies,
        Some(&hyprlayer_core::agent::support(Harness::Claude).prompts),
        &ws,
    );
    let stdin = launch_log(&sandbox, &terminal).join("stdin.log");
    let typed = io
        .handle()
        .block_on(eventually(SETTLE, || lines(&stdin) == delivered(&first)));
    let native = sessions(&io, &client, &ws, Stage::Revise).len() - revises;
    j.guard(
        "Fix CI opens a claude-code agent tab titled Fix CI, which receives the instruction, and starts no Revise session",
        cli && offered
            && clicked
            && shown
            && tab["key"].as_str().is_some_and(|k| k.starts_with("agent:claude-code"))
            && typed
            && native == 0,
        json!({ "typed": typed, "reviseSessions": native }),
    );
    shell.quit();
    drop(server);
    j.finish();
}
