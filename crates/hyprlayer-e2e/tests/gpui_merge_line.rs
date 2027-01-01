use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Focusable as _, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, point, px,
};
use hyprlayer_core::models::{
    MergeApproval, MergeBlock, MergeEntry, MergeEntryState, MergeGroup, MergeHold,
    MergeJoinPreview, MergeLine, MergeLineState, MergeMethod, MergeParty, MergePlace, MergePlaces,
    MergeRefusal, MergeStop,
};
use hyprlayer_core::repo_settings::ScriptSettings;
use hyprlayer_core::{Harness, Stage, WorktreeMode};
use hyprlayer_desktop::error::UiError;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::notify::{About, Target};
use hyprlayer_desktop::state::merge_line::TestMergeState;
use hyprlayer_e2e::desktop::{Shell, page, painted, sidebar_line};
use hyprlayer_e2e::fake_gh::{self, FakePr, open_pr};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);

fn column(dump: &Value, key: &str) -> Vec<String> {
    (dump["shell"]["board"]["columns"][key]
        .as_array()
        .into_iter())
    .flatten()
    .filter_map(|id| id.as_str().map(str::to_string))
    .collect()
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

fn passing_ci() -> Vec<Value> {
    vec![json!({
        "__typename": "CheckRun",
        "name": "ci",
        "status": "COMPLETED",
        "conclusion": "SUCCESS",
        "startedAt": "2026-01-01T00:00:00Z",
        "checkSuite": { "workflowRun": { "event": "pull_request", "workflow": { "name": "ci" } } },
    })]
}

fn pending_ci() -> Vec<Value> {
    vec![json!({
        "__typename": "CheckRun",
        "name": "ci",
        "status": "IN_PROGRESS",
        "conclusion": null,
        "startedAt": "2026-01-01T00:00:00Z",
        "checkSuite": { "workflowRun": { "event": "pull_request", "workflow": { "name": "ci" } } },
    })]
}

fn not_yet_pr(number: u32, base: &'static str) -> FakePr {
    FakePr {
        base,
        merge_state: "BLOCKED",
        checks: pending_ci(),
        ..FakePr::new(number, "OPEN")
    }
}

fn ready_pr(number: u32, base: &'static str) -> FakePr {
    FakePr {
        base,
        merge_state: "CLEAN",
        review_decision: "APPROVED",
        checks: passing_ci(),
        ..FakePr::new(number, "OPEN")
    }
}

const LIVE_CHECK: &str = if cfg!(windows) {
    "while (Test-Path \"$env:HL_PROJECT_PATH/../hold-check\") { Start-Sleep -Milliseconds 100 }\nif (Test-Path bad) { 'BAD ' + 'FILE'; exit 1 }"
} else {
    "while [ -f \"$HL_PROJECT_PATH/../hold-check\" ]; do sleep 0.1; done\nif [ -f bad ]; then printf 'BAD %s\\n' FILE; exit 1; fi"
};

struct Github {
    state: PathBuf,
    repo: PathBuf,
    bare: PathBuf,
}

fn stage_repo(sandbox: &mut Sandbox) -> Github {
    let state = fake_gh::stage(sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let repo = sandbox.fixture_repo("storefront", &[("README.md", "# storefront\n")]);
    let bare = fake_gh::github(sandbox, &state, &repo);
    Github { state, repo, bare }
}

impl Github {
    fn push(&self, sandbox: &Sandbox, branch: &str, onto: &str) {
        let name = format!("{}.txt", branch.replace('/', "_"));
        let body = format!("work on {branch}\n");
        self.push_files(sandbox, branch, onto, &[(&name, &body)]);
    }

    fn push_files(&self, sandbox: &Sandbox, branch: &str, onto: &str, files: &[(&str, &str)]) {
        let git = |args: &[&str]| sandbox.git(&self.repo, args);
        git(&["checkout", "--quiet", "-B", branch, onto]);
        for (path, content) in files {
            std::fs::write(self.repo.join(path), content).expect("write branch file");
        }
        let paths: Vec<&str> = std::iter::once("add")
            .chain(files.iter().map(|(path, _)| *path))
            .collect();
        git(&paths);
        git(&[
            "commit",
            "--quiet",
            "--message",
            &format!("Work on {branch}"),
        ]);
        git(&["push", "--quiet", "--force", "origin", branch]);
        git(&["checkout", "--quiet", "main"]);
    }

    fn aside(&self, sandbox: &Sandbox, files: &[(&str, &str)]) -> String {
        let git = |args: &[&str]| sandbox.git(&self.repo, args);
        git(&["fetch", "--quiet", "--refmap=", "origin", "main"]);
        git(&["checkout", "--quiet", "--detach", "FETCH_HEAD"]);
        for (path, content) in files {
            std::fs::write(self.repo.join(path), content).expect("write aside file");
        }
        let paths: Vec<&str> = std::iter::once("add")
            .chain(files.iter().map(|(path, _)| *path))
            .collect();
        git(&paths);
        git(&["commit", "--quiet", "--message", "Aside push"]);
        git(&[
            "push",
            "--quiet",
            "--force",
            "origin",
            "HEAD:refs/heads/aside",
        ]);
        git(&["checkout", "--quiet", "main"]);
        sandbox.git(&self.bare, &["rev-parse", "aside"])
    }

    fn remove_from_main(&self, sandbox: &Sandbox, path: &str) {
        let git = |args: &[&str]| sandbox.git(&self.repo, args);
        git(&["fetch", "--quiet", "--refmap=", "origin", "main"]);
        git(&["checkout", "--quiet", "--detach", "FETCH_HEAD"]);
        git(&["rm", "--quiet", path]);
        git(&["commit", "--quiet", "--message", "Fix main"]);
        git(&["push", "--quiet", "origin", "HEAD:refs/heads/main"]);
        git(&["checkout", "--quiet", "main"]);
    }

    fn settings(&self, check: Option<&str>) {
        let dir = self.repo.join(".hyprlayer");
        std::fs::create_dir_all(&dir).expect("create .hyprlayer dir");
        let text = match check {
            Some(cmd) => format!("[scripts]\ncheck = {}\n", json!(cmd)),
            None => String::new(),
        };
        std::fs::write(dir.join("settings.toml"), text).expect("write .hyprlayer/settings.toml");
    }
}

struct Ws {
    id: String,
    title: String,
    pr: u32,
    worktree: PathBuf,
}

fn create_branch_ws(
    io: &Io,
    j: &mut Journey,
    client: &RpcClient,
    project: &str,
    spec: (&str, &'static str, u32),
    attach: bool,
) -> Ws {
    let (title, branch, pr) = spec;
    let created = io
        .handle()
        .block_on(j.call(
            client,
            Request::CreateWorkstream {
                project_path: project.to_string(),
                title: title.to_string(),
                base: None,
                mode: WorktreeMode::Existing,
                branch: Some(branch.to_string()),
                branch_prefix: None,
            },
        ))
        .expect("create_workstream");
    let id = text(&created, "/item/id");
    let worktree = PathBuf::from(text(&created, "/item/worktreePath"));
    if attach {
        io.handle()
            .block_on(j.call(
                client,
                Request::AttachWorkstreamPr {
                    id: id.clone(),
                    pr_number: pr,
                },
            ))
            .expect("attach_workstream_pr");
    } else {
        let _ = io
            .handle()
            .block_on(client.workstream_pr_status(id.clone()));
    }
    Ws {
        id,
        title: title.to_string(),
        pr,
        worktree,
    }
}

fn entry(
    ws: &Ws,
    state: MergeEntryState,
    group_id: Option<&str>,
    next: bool,
    after: Vec<&str>,
    fixing_since: Option<f64>,
) -> MergeEntry {
    MergeEntry {
        workstream_id: ws.id.clone(),
        title: ws.title.clone(),
        pr_number: ws.pr,
        pr_url: format!("https://github.com/e2e/demo/pull/{}", ws.pr),
        method: MergeMethod::Squash,
        state,
        group_id: group_id.map(str::to_string),
        stacked_on: None,
        places: MergePlaces {
            next,
            after: after.into_iter().map(str::to_string).collect(),
        },
        agent_fixing_since: fixing_since,
        github_checks_pending: false,
        last_failure: None,
    }
}

fn sample_main_line(project: &str, ws: &[Ws], now: f64) -> MergeLine {
    let six_m = now - 6.0 * 60_000.0;
    let two_m = now - 2.0 * 60_000.0;
    MergeLine {
        project_path: project.to_string(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: vec![MergeGroup {
            id: "g1".to_string(),
            workstream_ids: vec![ws[0].id.clone(), ws[1].id.clone()],
            needs_ok: None,
        }],
        in_line: vec![
            entry(
                &ws[0],
                MergeEntryState::Checking { since: six_m },
                Some("g1"),
                false,
                vec![],
                None,
            ),
            entry(
                &ws[1],
                MergeEntryState::Checking { since: six_m },
                Some("g1"),
                false,
                vec![],
                None,
            ),
            entry(
                &ws[2],
                MergeEntryState::Waiting { place: 3 },
                None,
                true,
                vec![&ws[3].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[3],
                MergeEntryState::Waiting { place: 4 },
                None,
                true,
                vec![&ws[2].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[4],
                MergeEntryState::Waiting { place: 5 },
                None,
                false,
                vec![&ws[3].id],
                None,
            ),
        ],
        out: vec![entry(
            &ws[5],
            MergeEntryState::Failed {
                check: "tests".to_string(),
                output_tail: String::new(),
                since: two_m,
            },
            None,
            false,
            vec![],
            Some(two_m),
        )],
    }
}

fn sample_needs_ok_line(project: &str, ws: &[Ws], now: f64) -> MergeLine {
    let two_m = now - 2.0 * 60_000.0;
    MergeLine {
        project_path: project.to_string(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: vec![MergeGroup {
            id: "g-ok".to_string(),
            workstream_ids: vec![ws[0].id.clone(), ws[1].id.clone()],
            needs_ok: Some(MergeApproval("tok-1".to_string())),
        }],
        in_line: vec![
            entry(
                &ws[0],
                MergeEntryState::NeedsOk { since: two_m },
                Some("g-ok"),
                false,
                vec![],
                None,
            ),
            entry(
                &ws[1],
                MergeEntryState::NeedsOk { since: two_m },
                Some("g-ok"),
                false,
                vec![],
                None,
            ),
            entry(
                &ws[2],
                MergeEntryState::Waiting { place: 3 },
                None,
                true,
                vec![&ws[3].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[3],
                MergeEntryState::Waiting { place: 4 },
                None,
                true,
                vec![&ws[2].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[4],
                MergeEntryState::Waiting { place: 5 },
                None,
                true,
                vec![&ws[2].id, &ws[3].id],
                None,
            ),
        ],
        out: Vec::new(),
    }
}

fn sample_unshown_states_line(
    project: &str,
    ws: &[Ws],
    line_state: MergeLineState,
    now: f64,
) -> MergeLine {
    let two_m = now - 2.0 * 60_000.0;
    MergeLine {
        project_path: project.to_string(),
        target: "main".to_string(),
        state: line_state,
        groups: Vec::new(),
        in_line: vec![
            entry(
                &ws[0],
                MergeEntryState::Waiting { place: 1 },
                None,
                true,
                vec![],
                None,
            ),
            entry(
                &ws[1],
                MergeEntryState::WaitsForBase {
                    base: MergeParty {
                        pr_number: ws[0].pr,
                        workstream_id: Some(ws[0].id.clone()),
                        title: ws[0].title.clone(),
                    },
                    since: two_m,
                },
                None,
                false,
                vec![&ws[0].id],
                None,
            ),
        ],
        out: vec![
            entry(
                &ws[2],
                MergeEntryState::Blocked {
                    block: MergeBlock::NeedsReview,
                    detail: String::new(),
                    since: two_m,
                },
                None,
                false,
                vec![],
                None,
            ),
            entry(
                &ws[3],
                MergeEntryState::Conflict {
                    with: Some(MergeParty {
                        pr_number: ws[1].pr,
                        workstream_id: Some(ws[1].id.clone()),
                        title: ws[1].title.clone(),
                    }),
                    files: vec!["src/cart.rs".to_string()],
                    since: two_m,
                },
                None,
                false,
                vec![],
                None,
            ),
        ],
    }
}

fn seed_merge_state(shell: &mut Shell, state: Option<TestMergeState>) {
    shell.nav(move |n, _, cx| {
        n.services
            .merge_lines
            .update(cx, |ml, cx| ml.set_test_state(state, cx));
    });
    shell.next_frames(2);
}

fn dispatch_pointer(shell: &mut Shell, events: impl IntoIterator<Item = PlatformInput>) {
    shell.cx.run_until_parked();
    let _ = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            for event in events {
                window.dispatch_event(event, cx);
            }
        });
    shell.cx.run_until_parked();
    shell.next_frames(2);
}

fn begin_drag(shell: &mut Shell, from: Point<Pixels>, to: Point<Pixels>) {
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    let mid = point((from.x + to.x) * 0.5, (from.y + to.y) * 0.5);
    dispatch_pointer(
        shell,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: from,
                pressed_button: None,
                modifiers,
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: from,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: mid,
                pressed_button: Some(button),
                modifiers,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: to,
                pressed_button: Some(button),
                modifiers,
            }),
        ],
    );
}

fn release_drag(shell: &mut Shell, at: Point<Pixels>) {
    dispatch_pointer(
        shell,
        [PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers: Modifiers::default(),
            click_count: 1,
        })],
    );
}

fn center_of(shell: &mut Shell, id: &str) -> Point<Pixels> {
    let b = shell.bounds_of(id).expect("element bounds");
    point(
        b.origin.x + b.size.width * 0.5,
        b.origin.y + b.size.height * 0.5,
    )
}

#[test]
fn gpui_merge_line() {
    let io = Io::start();
    #[cfg(feature = "render-capture")]
    if std::env::var("HYPRLAYER_CAPTURE_MERGE_LINE").is_ok() {
        capture::run(&io);
        return;
    }
    let mut sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let gh = stage_repo(&mut sandbox);
    let mut j = Journey::new("gpui_merge_line", &sandbox);

    let specs: [(&str, &'static str, &'static str, u32); 7] = [
        ("Cart totals rounding", "cart-totals", "main", 412),
        ("Saved addresses", "saved-addresses", "main", 415),
        ("Guest checkout", "guest-checkout", "main", 420),
        ("Order history page", "order-history", "main", 417),
        ("Search filters", "search-filters", "order-history", 409),
        ("Checkout retries", "checkout-retries", "main", 421),
        ("Gift cards", "gift-cards", "main", 418),
    ];
    for (i, (_, branch, base, pr_num)) in specs.iter().enumerate() {
        if i == 5 {
            gh.push_files(&sandbox, branch, base, &[("bad", "fails check\n")]);
        } else {
            gh.push(&sandbox, branch, base);
        }
        open_pr(&gh.state, branch, not_yet_pr(*pr_num, base));
    }

    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &gh.repo));
    let mut ws = Vec::new();
    for (i, (title, branch, _, pr_num)) in specs.iter().enumerate() {
        let item = create_branch_ws(
            &io,
            &mut j,
            &client,
            &project,
            (title, branch, *pr_num),
            i != 6,
        );
        j.alias(&item.id, format!("$WS_{i}"));
        ws.push(item);
    }

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 900.0);
    let project_tile = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_tile));
    shell.click(&project_tile);
    let card0 = format!("card:{}", ws[0].id);
    shell.wait(SETTLE, |d| painted(d, &card0));

    j.step("empty queue: stacked PR shows disabled Merge, and dragging the top card up joins while put-back, down and sideways do not");
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["enabled"] == true
    });
    shell.right_click(&format!("card:{}", ws[4].id));
    let (stacked_disabled_menu, d_stacked_disabled) = shell.wait(Duration::from_secs(5), |d| {
        painted(d, "menu:merge-join-disabled")
    });
    let stacked_disabled_hint = stacked_disabled_menu
        && painted(&d_stacked_disabled, "menu:merge-join-disabled:hint")
        && !painted(&d_stacked_disabled, "menu:merge-join");
    shell.key("escape");
    shell.next_frames(2);

    let top_empty_id = column(&shell.dump(), "review")[0].clone();
    shell.right_click(&format!("card:{top_empty_id}"));
    shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
    shell.key("escape");
    shell.next_frames(2);

    let top_pt = center_of(&mut shell, &format!("card:{top_empty_id}"));
    let top_down = point(top_pt.x, top_pt.y + px(14.0));
    begin_drag(&mut shell, top_pt, top_down);
    let top_down_no_gap = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && !painted(&shell.dump(), "merge-drag-gap");
    release_drag(&mut shell, top_down);
    shell.next_frames(4);
    let top_down_no_join =
        top_down_no_gap && shell.dump()["shell"]["board"]["mergeLine"]["inLine"] == json!([]);

    let top_side = point(top_pt.x + px(18.0), top_pt.y);
    begin_drag(&mut shell, top_pt, top_side);
    let top_side_no_gap = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && !painted(&shell.dump(), "merge-drag-gap");
    release_drag(&mut shell, top_side);
    shell.next_frames(4);
    let top_side_no_join =
        top_side_no_gap && shell.dump()["shell"]["board"]["mergeLine"]["inLine"] == json!([]);

    let top_up = point(top_pt.x, top_pt.y - px(14.0));
    begin_drag(&mut shell, top_pt, top_up);
    let top_up_shows_gap = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"] == json!(0)
        && painted(&shell.dump(), "merge-drag-gap");
    dispatch_pointer(
        &mut shell,
        [PlatformInput::MouseMove(MouseMoveEvent {
            position: top_pt,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })],
    );
    let top_put_back_clears = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && !painted(&shell.dump(), "merge-drag-gap");
    release_drag(&mut shell, top_pt);
    shell.next_frames(4);
    let top_put_back_no_join =
        top_put_back_clears && shell.dump()["shell"]["board"]["mergeLine"]["inLine"] == json!([]);

    begin_drag(&mut shell, top_pt, top_up);
    release_drag(&mut shell, top_up);
    let (top_up_joined, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["pending"] == false
            && d["shell"]["board"]["mergeLine"]["inLine"] == json!([top_empty_id])
    });
    if top_up_joined {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(top_empty_id.clone()));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
        });
    }
    j.guard(
        "empty queue: stacked PR shows disabled Merge with base PR reason, and top card joins on drag-up only",
        stacked_disabled_hint
            && top_down_no_join
            && top_side_no_join
            && top_up_shows_gap
            && top_put_back_no_join
            && top_up_joined,
        json!({
            "stackedDisabledHint": stacked_disabled_hint,
            "topDownNoJoin": top_down_no_join,
            "topSideNoJoin": top_side_no_join,
            "topUpShowsGap": top_up_shows_gap,
            "topPutBackNoJoin": top_put_back_no_join,
            "topUpJoined": top_up_joined,
        }),
    );

    j.step("merge number keeps at least 6px from the neighbour card without shifting cards when a queue starts or ends");
    shell.resize(1440.0, 900.0);
    let empty_state = || TestMergeState {
        enabled: true,
        lines: HashMap::new(),
        previews: HashMap::new(),
        methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
        refuse_next: None,
        actions: Vec::new(),
    };
    seed_merge_state(&mut shell, Some(empty_state()));
    shell.next_frames(3);
    let rev_card_key = format!("card:{}", ws[2].id);
    let before_card = shell
        .bounds_of(&rev_card_key)
        .expect("review card before queue");

    let mut line_now = sample_needs_ok_line(&project, &ws, now_ms());
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![line_now.clone()])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.next_frames(3);
    let queued_card = shell
        .bounds_of(&rev_card_key)
        .expect("review card with queue");
    let wait_card = shell
        .bounds_of(&format!("card:{}", ws[0].id))
        .expect("waiting card with queue");
    let num1 = shell
        .bounds_of(&format!("merge-number:{}:1", ws[0].id))
        .expect("merge number 1 bounds");
    let num3 = shell
        .bounds_of(&format!("merge-number:{}:3", ws[2].id))
        .expect("merge number 3 bounds");
    let impl_col = shell
        .bounds_of("column:implementing")
        .expect("implementing col");
    let neighbor_gap_1440 = f32::from(num3.left() - wait_card.right());
    let own_gap_1440 = f32::from(queued_card.left() - num3.right());
    let waiting_neighbor_gap = f32::from(num1.left() - impl_col.right());
    let waiting_own_gap = f32::from(wait_card.left() - num1.right());

    seed_merge_state(&mut shell, Some(empty_state()));
    shell.next_frames(3);
    let after_card = shell
        .bounds_of(&rev_card_key)
        .expect("review card after queue");
    let no_card_shift = (f32::from(queued_card.origin.x) - f32::from(before_card.origin.x)).abs()
        < 0.5
        && (f32::from(queued_card.size.width) - f32::from(before_card.size.width)).abs() < 0.5
        && (f32::from(after_card.origin.x) - f32::from(before_card.origin.x)).abs() < 0.5
        && (f32::from(after_card.size.width) - f32::from(before_card.size.width)).abs() < 0.5;

    let mut two_digit_entries: Vec<MergeEntry> = (0..9)
        .map(|i| MergeEntry {
            workstream_id: format!("pad-{i}"),
            title: format!("Pad {i}"),
            pr_number: 900 + i,
            pr_url: format!("https://github.com/e2e/demo/pull/{}", 900 + i),
            method: MergeMethod::Squash,
            state: MergeEntryState::Waiting { place: i + 1 },
            group_id: None,
            stacked_on: None,
            places: MergePlaces {
                next: false,
                after: Vec::new(),
            },
            agent_fixing_since: None,
            github_checks_pending: false,
            last_failure: None,
        })
        .collect();
    two_digit_entries.push(line_now.in_line[0].clone());
    two_digit_entries.push(line_now.in_line[2].clone());
    line_now.in_line = two_digit_entries;
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![line_now.clone()])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.next_frames(3);
    let wait_card_10 = shell
        .bounds_of(&format!("card:{}", ws[0].id))
        .expect("waiting card 10");
    let rev_card_11 = shell.bounds_of(&rev_card_key).expect("review card 11");
    let num11 = shell
        .bounds_of(&format!("merge-number:{}:11", ws[2].id))
        .expect("merge number 11 bounds");
    let two_digit_neighbor_gap = f32::from(num11.left() - wait_card_10.right());
    let two_digit_own_gap = f32::from(rev_card_11.left() - num11.right());

    shell.nav(|n, _, cx| {
        n.set_appearance(
            |a| {
                a.text_size = hyprlayer_desktop::appearance::TextSize::Larger;
                a.zoom = a.zoom_step(true);
            },
            cx,
        );
    });
    shell.next_frames(3);
    shell.nav(|n, _, cx| {
        n.board.read(cx).set_scroll_offsets(-300.0, 0.0);
    });
    shell.next_frames(3);
    let zoom_scale = 1.2_f32;
    let wait_card_zoom = shell
        .bounds_of(&format!("card:{}", ws[0].id))
        .expect("waiting card zoomed");
    let rev_card_zoom = shell.bounds_of(&rev_card_key).expect("review card zoomed");
    let num11_zoom = shell
        .bounds_of(&format!("merge-number:{}:11", ws[2].id))
        .expect("merge number 11 zoomed");
    let zoom_neighbor_gap = f32::from(num11_zoom.left() - wait_card_zoom.right());
    let zoom_own_gap = f32::from(rev_card_zoom.left() - num11_zoom.right());
    let zoom_two_digit_clear = zoom_neighbor_gap >= 4.0 * zoom_scale && zoom_own_gap >= 0.0;

    shell.nav(|n, _, cx| {
        n.set_appearance(
            |a| {
                a.text_size = hyprlayer_desktop::appearance::TextSize::Default;
                a.zoom = 0;
            },
            cx,
        );
    });
    shell.resize(1180.0, 620.0);
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(
                project.clone(),
                vec![sample_needs_ok_line(&project, &ws, now_ms())],
            )]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.next_frames(3);
    shell.nav(|n, _, cx| {
        n.board.read(cx).set_scroll_offsets(-300.0, 0.0);
    });
    shell.next_frames(3);
    let rev_card_min = shell.bounds_of(&rev_card_key).expect("review card min win");
    let wait_card_min = shell
        .bounds_of(&format!("card:{}", ws[0].id))
        .expect("waiting card min win");
    let num3_min = shell
        .bounds_of(&format!("merge-number:{}:3", ws[2].id))
        .expect("merge number 3 min win");
    let min_window_neighbor_gap = f32::from(num3_min.left() - wait_card_min.right());
    let min_window_own_gap = f32::from(rev_card_min.left() - num3_min.right());

    seed_merge_state(&mut shell, None);
    shell.nav(|n, _, cx| {
        n.board.read(cx).set_scroll_offsets(0.0, 0.0);
    });
    shell.resize(1440.0, 900.0);
    shell.next_frames(3);

    j.note(
        "mergeNumberGaps",
        json!({
            "beforeX": f32::from(before_card.origin.x),
            "queuedX": f32::from(queued_card.origin.x),
            "afterX": f32::from(after_card.origin.x),
            "num3Width": f32::from(num3.size.width),
            "num11Width": f32::from(num11.size.width),
            "num11ZoomWidth": f32::from(num11_zoom.size.width),
            "neighborGap1440": neighbor_gap_1440,
            "ownGap1440": own_gap_1440,
            "waitingNeighborGap": waiting_neighbor_gap,
            "waitingOwnGap": waiting_own_gap,
            "minWindowNeighborGap": min_window_neighbor_gap,
            "minWindowOwnGap": min_window_own_gap,
            "twoDigitNeighborGap": two_digit_neighbor_gap,
            "twoDigitOwnGap": two_digit_own_gap,
            "zoomNeighborGap": zoom_neighbor_gap,
            "zoomOwnGap": zoom_own_gap,
        }),
    );
    j.guard(
        "merge number keeps >= 6px from neighbour card, sits closer to its own card, and never shifts cards",
        no_card_shift
            && neighbor_gap_1440 >= 6.0
            && own_gap_1440 >= 2.0
            && neighbor_gap_1440 > own_gap_1440
            && waiting_neighbor_gap >= 6.0
            && waiting_own_gap >= 2.0
            && min_window_neighbor_gap >= 6.0
            && min_window_own_gap >= 2.0
            && two_digit_neighbor_gap >= 5.0
            && two_digit_own_gap >= 1.0
            && zoom_two_digit_clear,
        json!({
            "noCardShift": no_card_shift,
            "neighborGap1440Ok": neighbor_gap_1440 >= 6.0,
            "ownGap1440Ok": own_gap_1440 >= 2.0 && neighbor_gap_1440 > own_gap_1440,
            "waitingNeighborGapOk": waiting_neighbor_gap >= 6.0 && waiting_own_gap >= 2.0,
            "minWindowGapOk": min_window_neighbor_gap >= 6.0 && min_window_own_gap >= 2.0,
            "twoDigitClear": two_digit_neighbor_gap >= 5.0 && two_digit_own_gap >= 1.0,
            "zoomTwoDigitClear": zoom_two_digit_clear,
        }),
    );

    j.step("cards held for a failing check, between two under test and one that waits");
    let held_at = now_ms();
    let red = || MergeEntryState::Blocked {
        block: MergeBlock::ChecksFailing,
        detail: "lint".to_string(),
        since: held_at,
    };
    let mut two_held = sample_main_line(&project, &ws, held_at);
    two_held.in_line[2].state = red();
    two_held.in_line[3].state = red();
    two_held.in_line[4].places.after = vec![ws[2].id.clone()];
    let show = |shell: &mut Shell, line: &MergeLine| {
        seed_merge_state(
            shell,
            Some(TestMergeState {
                enabled: true,
                lines: HashMap::from([(project.clone(), vec![line.clone()])]),
                previews: HashMap::new(),
                methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
                refuse_next: None,
                actions: Vec::new(),
            }),
        );
        shell.next_frames(3);
        shell.dump()
    };
    let numbers = |d: &Value| {
        ws[..5]
            .iter()
            .map(|w| (1..=5).find(|n| painted(d, &format!("merge-number:{}:{n}", w.id))))
            .collect::<Vec<Option<u32>>>()
    };
    let tags = |d: &Value| {
        ws[..5]
            .iter()
            .map(|w| {
                (1..=5)
                    .flat_map(|n| [format!("CHECKING {n}"), format!("MERGE {n}")])
                    .find(|tag| painted(d, &format!("sidebar-chip:{}:{tag}", w.id)))
            })
            .collect::<Vec<Option<String>>>()
    };
    let pill = |line: &MergeLine| {
        hyprlayer_desktop::state::merge_line::entry_place_pill(line, &line.in_line[4])
    };
    let foot_of = |line: &MergeLine, at: usize| {
        hyprlayer_desktop::state::merge_line::merge_foot(
            hyprlayer_desktop::state::merge_line::find_entry(
                std::slice::from_ref(line),
                &line.in_line[at].workstream_id,
            )
            .expect("the entry"),
            held_at,
        )
        .text
    };
    let d = show(&mut shell, &two_held);
    let (held_numbers, held_tags, held_pill) = (numbers(&d), tags(&d), pill(&two_held));

    let mut gaps = Vec::new();
    for (dragged, over) in [(4, 2), (2, 4)] {
        let from = center_of(&mut shell, &format!("card:{}", ws[dragged].id));
        let below = shell
            .bounds_of(&format!("card:{}", ws[over].id))
            .expect("the card above the gap");
        let below = point(
            below.origin.x + below.size.width * 0.5,
            below.bottom() - px(4.0),
        );
        begin_drag(&mut shell, from, below);
        let d = shell.dump();
        let number = (0..=5).find(|n| painted(&d, &format!("merge-drag-number:{n}")));
        gaps.push(json!([
            painted(&d, "merge-drag-gap"),
            number,
            numbers(&d)[4]
        ]));
        shell.key("escape");
        shell.next_frames(2);
        release_drag(&mut shell, below);
    }

    let mut one_held = two_held.clone();
    one_held.in_line[2].state = MergeEntryState::Waiting { place: 3 };
    let d = show(&mut shell, &one_held);
    let (cleared_numbers, cleared_tags, cleared_pill) = (numbers(&d), tags(&d), pill(&one_held));
    j.guard(
        "the numbers read as merge order: a held card has none, and takes its own back once it carries on",
        held_numbers == [Some(1), Some(2), None, None, Some(3)]
            && held_tags
                == [Some("CHECKING 1"), Some("CHECKING 2"), None, None, Some("MERGE 3")]
                    .map(|t| t.map(str::to_string))
            && held_pill == "Queue 3"
            && gaps == [json!([true, 3, null]), json!([true, null, 3])]
            && cleared_numbers == [Some(1), Some(2), Some(3), None, Some(4)]
            && cleared_tags[2].as_deref() == Some("MERGE 3")
            && cleared_tags[4].as_deref() == Some("MERGE 4")
            && cleared_pill == "Queue 4",
        json!({ "held": held_numbers, "tags": held_tags, "pill": held_pill, "gaps": gaps,
            "cleared": cleared_numbers, "clearedTags": cleared_tags, "clearedPill": cleared_pill }),
    );

    let earlier = MergeEntryState::Failed {
        check: "cargo test".to_string(),
        output_tail: "failed".to_string(),
        since: held_at,
    };
    let mut again = two_held.clone();
    again.in_line[2].last_failure = Some(earlier);
    let while_red = foot_of(&again, 2);
    again.in_line[2].state = MergeEntryState::Waiting { place: 3 };
    again.in_line[2].github_checks_pending = true;
    let while_running = foot_of(&again, 2);
    let detail = format!("card-merge-detail:{}", ws[2].id);
    let running_opens = painted(&show(&mut shell, &again), &detail);
    again.in_line[2].github_checks_pending = false;
    let once_ended = foot_of(&again, 2);
    let ended_opens = painted(&show(&mut shell, &again), &detail);
    j.guard(
        "a red check shows first, then the checks it waits for, and its earlier result only after them",
        while_red == "Checks failing: lint"
            && while_running == "GitHub checks"
            && once_ended == "Check failed"
            && !running_opens
            && ended_opens,
        json!({ "red": while_red, "running": while_running, "ended": once_ended,
            "opens": [running_opens, ended_opens] }),
    );

    seed_merge_state(&mut shell, None);

    j.step("live engine: right-click joins the line, announces MergeLineChanged, and updates board order and sidebar MERGE chips");
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["enabled"] == true
    });
    shell.right_click(&format!("card:{}", ws[2].id));
    let (live_join_item, _) = shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
    shell.click("menu:merge-join");
    let (live_joined, d_live1) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id])
            && painted(d, &format!("sidebar-chip:{}:MERGE 1", ws[2].id))
    });
    io.handle()
        .block_on(j.call(
            &client,
            Request::JoinMergeLine {
                workstream_id: ws[3].id.clone(),
                place: MergePlace::Back,
                method: None,
            },
        ))
        .expect("join ws3");
    let (event_synced, d_live2) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id])
            && painted(d, &format!("sidebar-chip:{}:MERGE 2", ws[3].id))
    });
    j.guard(
        "live join_merge_line and MergeLineChanged update Review order and MERGE 1 / MERGE 2 chips",
        live_join_item
            && live_joined
            && event_synced
            && column(&d_live2, "review")[..2] == [ws[2].id.clone(), ws[3].id.clone()],
        json!({
            "inLine1": d_live1["shell"]["board"]["mergeLine"]["inLine"],
            "inLine2": d_live2["shell"]["board"]["mergeLine"]["inLine"],
        }),
    );

    j.step("live engine: right-click Merge next, drag reorder, stacked PR refusal, Escape cancel, and drag join all persist");
    shell.right_click(&format!("card:{}", ws[3].id));
    let (has_next, _) = shell.wait(SETTLE, |d| painted(d, "menu:merge-next"));
    shell.click("menu:merge-next");
    let (moved_next, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[3].id, ws[2].id])
    });

    shell.right_click(&format!("card:{}", ws[4].id));
    let (stacked_preview, d_stacked_menu) = shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
    let stacked_no_next = !painted(&d_stacked_menu, "menu:merge-next");
    shell.click("menu:merge-join");
    let (stacked_joined, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[3].id, ws[2].id, ws[4].id])
    });

    let ws4_pt = center_of(&mut shell, &format!("card:{}", ws[4].id));
    let ws3_b = shell
        .bounds_of(&format!("card:{}", ws[3].id))
        .expect("ws3 bounds");
    let above_ws3 = point(
        ws3_b.origin.x + ws3_b.size.width * 0.5,
        ws3_b.origin.y + px(8.0),
    );
    begin_drag(&mut shell, ws4_pt, above_ws3);
    let d_refused = shell.dump();
    let stacked_drag_refused = d_refused["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && d_refused["shell"]["board"]["mergeLine"]["refusedDrop"] == json!(true);
    release_drag(&mut shell, above_ws3);

    let ws2_pt = center_of(&mut shell, &format!("card:{}", ws[2].id));
    begin_drag(&mut shell, ws2_pt, above_ws3);
    let d_mid = shell.dump();
    let mid_drag_ok = d_mid["shell"]["board"]["mergeLine"]["dragging"] == json!(ws[2].id)
        && painted(&d_mid, "merge-drag-gap")
        && painted(&d_mid, "merge-drag-lifted")
        && painted(&d_mid, "merge-drag-number:1")
        && painted(&d_mid, &format!("merge-number:{}:2", ws[3].id))
        && painted(&d_mid, &format!("merge-number:{}:3", ws[4].id));
    shell.key("escape");
    shell.next_frames(2);
    let d_esc = shell.dump();
    let esc_cancelled = d_esc["shell"]["board"]["mergeLine"]["dragging"].is_null()
        && column(&d_esc, "review")[..3] == [ws[3].id.clone(), ws[2].id.clone(), ws[4].id.clone()]
        && painted(&d_esc, &format!("merge-number:{}:1", ws[3].id))
        && painted(&d_esc, &format!("merge-number:{}:2", ws[2].id))
        && painted(&d_esc, &format!("merge-number:{}:3", ws[4].id));
    release_drag(&mut shell, above_ws3);

    let ws2_pt = center_of(&mut shell, &format!("card:{}", ws[2].id));
    begin_drag(&mut shell, ws2_pt, above_ws3);
    release_drag(&mut shell, above_ws3);
    let (drag_moved_live, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["pending"] == false
            && d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
    });

    let ws6_pt = center_of(&mut shell, &format!("card:{}", ws[6].id));
    let ws2_b = shell
        .bounds_of(&format!("card:{}", ws[2].id))
        .expect("ws2 bounds");
    let above_ws2 = point(
        ws2_b.origin.x + ws2_b.size.width * 0.5,
        ws2_b.origin.y + px(8.0),
    );
    begin_drag(&mut shell, ws6_pt, above_ws2);
    release_drag(&mut shell, above_ws2);
    let (drag_joined_live, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["pending"] == false
            && d["shell"]["board"]["mergeLine"]["inLine"]
                == json!([ws[6].id, ws[2].id, ws[3].id, ws[4].id])
    });

    shell.right_click(&format!("card:{}", ws[6].id));
    shell.wait(SETTLE, |d| painted(d, "menu:merge-take-out"));
    shell.click("menu:merge-take-out");
    let (taken_out_live, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
    });
    j.guard(
        "live menu move, stacked preview/refusal, Escape cancel, drag move, drag join, and take out all work",
        has_next
            && moved_next
            && stacked_preview
            && stacked_no_next
            && stacked_joined
            && stacked_drag_refused
            && mid_drag_ok
            && esc_cancelled
            && drag_moved_live
            && drag_joined_live
            && taken_out_live,
        json!({
            "movedNext": moved_next,
            "stackedNoNext": stacked_no_next,
            "stackedDragRefused": stacked_drag_refused,
            "midDragOk": mid_drag_ok,
            "escCancelled": esc_cancelled,
            "dragMovedLive": drag_moved_live,
            "dragJoinedLive": drag_joined_live,
            "takenOutLive": taken_out_live,
        }),
    );

    j.step("regressions 1, 2, 4, 5: observed PR menu, slip clicks, drop outside Review, and mid-drag take-out");
    shell.right_click(&format!("card:{}", ws[6].id));
    let (obs_menu_open, d_obs) = shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
    let obs_attach_only = obs_menu_open
        && painted(&d_obs, "menu:attach-pr")
        && !painted(&d_obs, "menu:change-pr")
        && !painted(&d_obs, "menu:detach-pr");
    shell.key("escape");

    let review_now = column(&shell.dump(), "review");
    let first_below = review_now[3].clone();
    shell.right_click(&format!("card:{first_below}"));
    shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
    shell.key("escape");

    let fb_pt = center_of(&mut shell, &format!("card:{first_below}"));
    let fb_down = point(fb_pt.x, fb_pt.y + px(14.0));
    begin_drag(&mut shell, fb_pt, fb_down);
    let fb_down_no_gap = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && !painted(&shell.dump(), "merge-drag-gap");
    release_drag(&mut shell, fb_down);
    shell.next_frames(4);
    let fb_down_no_join = fb_down_no_gap
        && shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
            == json!([ws[2].id, ws[3].id, ws[4].id]);

    let fb_small_up = point(fb_pt.x, fb_pt.y - px(10.0));
    begin_drag(&mut shell, fb_pt, fb_small_up);
    let fb_small_up_no_gap = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && !painted(&shell.dump(), "merge-drag-gap");
    release_drag(&mut shell, fb_small_up);
    shell.next_frames(4);
    let fb_small_up_no_join = fb_small_up_no_gap
        && shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
            == json!([ws[2].id, ws[3].id, ws[4].id]);
    if !fb_small_up_no_join {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(first_below.clone()));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
        });
    }

    let fb_up = point(fb_pt.x, fb_pt.y - px(14.0));
    begin_drag(&mut shell, fb_pt, fb_up);
    let fb_up_shows_gap = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"] == json!(3)
        && painted(&shell.dump(), "merge-drag-gap");
    dispatch_pointer(
        &mut shell,
        [PlatformInput::MouseMove(MouseMoveEvent {
            position: fb_pt,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })],
    );
    let fb_put_back_clears = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && !painted(&shell.dump(), "merge-drag-gap");
    release_drag(&mut shell, fb_pt);
    shell.next_frames(4);
    let fb_put_back_no_join = fb_put_back_clears
        && shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
            == json!([ws[2].id, ws[3].id, ws[4].id]);

    begin_drag(&mut shell, fb_pt, fb_up);
    release_drag(&mut shell, fb_up);
    let (fb_up_joined, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["pending"] == false
            && d["shell"]["board"]["mergeLine"]["inLine"]
                == json!([ws[2].id, ws[3].id, ws[4].id, first_below])
    });
    if fb_up_joined {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(first_below.clone()));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
        });
    }

    shell.resize(1440.0, 560.0);
    shell.next_frames(4);
    let rev_scroll_pt = center_of(&mut shell, "column:review");
    dispatch_pointer(
        &mut shell,
        [PlatformInput::Scroll(ScrollEvent {
            position: rev_scroll_pt,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-180.0))),
            ..Default::default()
        })],
    );
    shell.next_frames(4);
    let fb_scrolled_pt = center_of(&mut shell, &format!("card:{first_below}"));
    let fb_scrolled_up = point(fb_scrolled_pt.x, fb_scrolled_pt.y - px(14.0));
    begin_drag(&mut shell, fb_scrolled_pt, fb_scrolled_up);
    let fb_scrolled_shows_gap = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"]
        == json!(3)
        && painted(&shell.dump(), "merge-drag-gap");
    release_drag(&mut shell, fb_scrolled_up);
    let (fb_scrolled_joined, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["pending"] == false
            && d["shell"]["board"]["mergeLine"]["inLine"]
                == json!([ws[2].id, ws[3].id, ws[4].id, first_below])
    });
    if fb_scrolled_joined {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(first_below.clone()));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
        });
    }

    let extra_for_bottom = [ws[0].id.clone(), ws[1].id.clone(), ws[5].id.clone()];
    for extra in &extra_for_bottom {
        io.handle()
            .block_on(client.join_merge_line(extra.clone(), MergePlace::Back, None))
            .expect("join extra card for bottom scroll slip test");
    }
    let six_queued = json!([ws[2].id, ws[3].id, ws[4].id, ws[0].id, ws[1].id, ws[5].id]);
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == six_queued
    });
    let last_outside = column(&shell.dump(), "review")[6].clone();
    shell.right_click(&format!("card:{last_outside}"));
    shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
    shell.key("escape");
    shell.next_frames(2);
    let rev_bot_pt = center_of(&mut shell, "column:review");
    dispatch_pointer(
        &mut shell,
        [PlatformInput::Scroll(ScrollEvent {
            position: rev_bot_pt,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
            ..Default::default()
        })],
    );
    shell.next_frames(4);

    let bot_out_pt = center_of(&mut shell, &format!("card:{last_outside}"));
    let bot_out_down = point(bot_out_pt.x, bot_out_pt.y + px(8.0));
    begin_drag(&mut shell, bot_out_pt, bot_out_down);
    release_drag(&mut shell, bot_out_down);
    shell.next_frames(4);
    let bottom_outside_down_no_join = shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
        == six_queued
        && shell.dump()["shell"]["board"]["mergeLine"]["pending"] == false;
    if !bottom_outside_down_no_join {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(last_outside.clone()));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == six_queued
        });
        dispatch_pointer(
            &mut shell,
            [PlatformInput::Scroll(ScrollEvent {
                position: rev_bot_pt,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
                ..Default::default()
            })],
        );
        shell.next_frames(4);
    }

    let bot_out_pt = center_of(&mut shell, &format!("card:{last_outside}"));
    let bot_out_side = point(bot_out_pt.x + px(8.0), bot_out_pt.y);
    begin_drag(&mut shell, bot_out_pt, bot_out_side);
    release_drag(&mut shell, bot_out_side);
    shell.next_frames(4);
    let bottom_outside_side_no_join = shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
        == six_queued
        && shell.dump()["shell"]["board"]["mergeLine"]["pending"] == false;
    if !bottom_outside_side_no_join {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(last_outside.clone()));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == six_queued
        });
        dispatch_pointer(
            &mut shell,
            [PlatformInput::Scroll(ScrollEvent {
                position: rev_bot_pt,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
                ..Default::default()
            })],
        );
        shell.next_frames(4);
    }

    let bot_q_id = ws[5].id.clone();
    let bot_q_pt = center_of(&mut shell, &format!("card:{bot_q_id}"));
    let bot_q_down = point(bot_q_pt.x, bot_q_pt.y + px(8.0));
    begin_drag(&mut shell, bot_q_pt, bot_q_down);
    release_drag(&mut shell, bot_q_down);
    shell.next_frames(4);
    let bottom_queued_down_no_move = shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
        == six_queued
        && shell.dump()["shell"]["board"]["mergeLine"]["pending"] == false;
    if !bottom_queued_down_no_move {
        let _ = io
            .handle()
            .block_on(client.move_merge_entry(bot_q_id.clone(), MergePlace::Back));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == six_queued
        });
        dispatch_pointer(
            &mut shell,
            [PlatformInput::Scroll(ScrollEvent {
                position: rev_bot_pt,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-600.0))),
                ..Default::default()
            })],
        );
        shell.next_frames(4);
    }

    let bot_q_pt = center_of(&mut shell, &format!("card:{bot_q_id}"));
    let bot_q_side = point(bot_q_pt.x + px(8.0), bot_q_pt.y);
    begin_drag(&mut shell, bot_q_pt, bot_q_side);
    release_drag(&mut shell, bot_q_side);
    shell.next_frames(4);
    let bottom_queued_side_no_move = shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
        == six_queued
        && shell.dump()["shell"]["board"]["mergeLine"]["pending"] == false;

    for extra in &extra_for_bottom {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(extra.clone()));
    }
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
    });

    shell.resize(1440.0, 900.0);
    let rev_reset_pt = center_of(&mut shell, "column:review");
    dispatch_pointer(
        &mut shell,
        [PlatformInput::Scroll(ScrollEvent {
            position: rev_reset_pt,
            delta: ScrollDelta::Pixels(point(px(0.0), px(300.0))),
            ..Default::default()
        })],
    );
    shell.next_frames(4);

    shell.right_click(&format!("card:{}", ws[2].id));
    let (after_row_painted, d_first_menu) = shell.wait(Duration::from_secs(5), |d| {
        painted(d, "menu:merge-after") && painted(d, "menu:merge-take-out")
    });
    let already_next_omits_next = after_row_painted && !painted(&d_first_menu, "menu:merge-next");
    let after_row_same_height = after_row_painted
        && shell
            .bounds_of("menu:merge-after")
            .zip(shell.bounds_of("menu:merge-take-out"))
            .is_some_and(|(a, b)| {
                (f32::from(a.size.height) - f32::from(b.size.height)).abs() < 1.5
            });
    let mut after_submenu_moved = false;
    if after_row_painted {
        shell.hover("menu:merge-after");
        let sub_id = format!("menu:merge-after:{}", ws[3].id);
        let (sub_open, _) = shell.wait(Duration::from_secs(3), |d| painted(d, &sub_id));
        if sub_open {
            shell.click(&sub_id);
            let (moved, _) = shell.wait(Duration::from_secs(5), |d| {
                d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[3].id, ws[2].id, ws[4].id])
            });
            after_submenu_moved = moved;
            if moved {
                let _ = io
                    .handle()
                    .block_on(client.move_merge_entry(ws[2].id.clone(), MergePlace::Next));
                shell.wait(SETTLE, |d| {
                    d["shell"]["board"]["mergeLine"]["inLine"]
                        == json!([ws[2].id, ws[3].id, ws[4].id])
                });
            }
        }
    } else {
        shell.key("escape");
    }

    let now_check = now_ms();
    let sample_chk = sample_main_line(&project, &ws, now_check);
    let fresh_line = MergeLine {
        in_line: vec![
            entry(
                &ws[0],
                MergeEntryState::Checking {
                    since: now_check - 5_000.0,
                },
                None,
                false,
                vec![],
                None,
            ),
            entry(
                &ws[1],
                MergeEntryState::Merged {
                    at: now_check - 5_000.0,
                },
                None,
                false,
                vec![],
                None,
            ),
            entry(
                &ws[2],
                MergeEntryState::Waiting { place: 3 },
                None,
                false,
                vec![],
                None,
            ),
        ],
        ..sample_chk
    };
    let fresh_checking_label = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(
            std::slice::from_ref(&fresh_line),
            &ws[0].id,
        )
        .expect("fresh checking"),
        now_check,
    )
    .text;
    let fresh_merged_label = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(
            std::slice::from_ref(&fresh_line),
            &ws[1].id,
        )
        .expect("fresh merged"),
        now_check,
    )
    .text;
    let waiting_foot_empty = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(
            std::slice::from_ref(&fresh_line),
            &ws[2].id,
        )
        .expect("fresh waiting"),
        now_check,
    )
    .text
    .is_empty();
    let first_minute_labels_ok = fresh_checking_label == "Checking"
        && fresh_merged_label == "Merged just now"
        && waiting_foot_empty;

    j.guard(
        "adjacent card joins on drag-up (unscrolled and scrolled), ignores down/put-back/10px-up/bottom-slips, Merge after matches row height, already-next omits Merge next, and first-minute/waiting labels are right",
        fb_down_no_join
            && fb_small_up_no_join
            && fb_up_shows_gap
            && fb_put_back_no_join
            && fb_up_joined
            && fb_scrolled_shows_gap
            && fb_scrolled_joined
            && bottom_outside_down_no_join
            && bottom_outside_side_no_join
            && bottom_queued_down_no_move
            && bottom_queued_side_no_move
            && already_next_omits_next
            && after_row_same_height
            && after_submenu_moved
            && first_minute_labels_ok,
        json!({
            "fbDownNoJoin": fb_down_no_join,
            "fbSmallUpNoJoin": fb_small_up_no_join,
            "fbUpShowsGap": fb_up_shows_gap,
            "fbPutBackNoJoin": fb_put_back_no_join,
            "fbUpJoined": fb_up_joined,
            "fbScrolledShowsGap": fb_scrolled_shows_gap,
            "fbScrolledJoined": fb_scrolled_joined,
            "bottomOutsideDownNoJoin": bottom_outside_down_no_join,
            "bottomOutsideSideNoJoin": bottom_outside_side_no_join,
            "bottomQueuedDownNoMove": bottom_queued_down_no_move,
            "bottomQueuedSideNoMove": bottom_queued_side_no_move,
            "alreadyNextOmitsNext": already_next_omits_next,
            "afterRowSameHeight": after_row_same_height,
            "afterSubmenuMoved": after_submenu_moved,
            "freshChecking": fresh_checking_label,
            "freshMerged": fresh_merged_label,
            "waitingFootEmpty": waiting_foot_empty,
        }),
    );

    let fb_pt = center_of(&mut shell, &format!("card:{first_below}"));
    let slip_6 = point(fb_pt.x, fb_pt.y + px(6.0));
    begin_drag(&mut shell, fb_pt, slip_6);
    release_drag(&mut shell, slip_6);
    shell.next_frames(5);
    let slip6_did_not_join = shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
        == json!([ws[2].id, ws[3].id, ws[4].id]);
    if !slip6_did_not_join {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(first_below.clone()));
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
        });
    }

    let fb_pt = center_of(&mut shell, &format!("card:{first_below}"));
    let slip_5 = point(fb_pt.x + px(5.0), fb_pt.y);
    dispatch_pointer(
        &mut shell,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: fb_pt,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: fb_pt,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: slip_5,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
        ],
    );
    let slip5_not_lifted = shell.dump()["shell"]["board"]["mergeLine"]["dragging"].is_null();
    release_drag(&mut shell, slip_5);
    let (slip5_opened, _) = shell.wait(Duration::from_secs(3), |d| page(d) == "workstream");
    let proj_back = project.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&proj_back), cx));
    shell.wait(SETTLE, |d| painted(d, &format!("card:{}", ws[3].id)));

    let ws3_pt = center_of(&mut shell, &format!("card:{}", ws[3].id));
    let ws2_b = shell
        .bounds_of(&format!("card:{}", ws[2].id))
        .expect("ws2 bounds");
    let over_ws2 = point(
        ws2_b.origin.x + ws2_b.size.width * 0.5,
        ws2_b.origin.y + px(8.0),
    );
    let sidebar_pt = center_of(&mut shell, &project_tile);
    let merged_b = shell.bounds_of("column:merged").expect("merged bounds");
    let over_merged = point(
        merged_b.origin.x + px(40.0),
        merged_b.origin.y + merged_b.size.height * 0.3,
    );
    let lead_pt = center_of(&mut shell, "lead-dock");
    let review_b = shell.bounds_of("column:review").expect("review bounds");
    let above_review = point(
        review_b.origin.x + review_b.size.width * 0.5,
        (review_b.origin.y - px(24.0)).max(px(4.0)),
    );
    let mut outside_ok = true;
    for outside in [sidebar_pt, over_merged, lead_pt, above_review] {
        begin_drag(&mut shell, ws3_pt, over_ws2);
        dispatch_pointer(
            &mut shell,
            [PlatformInput::MouseMove(MouseMoveEvent {
                position: outside,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            })],
        );
        let cleared = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
            && shell.dump()["shell"]["board"]["mergeLine"]["refusedDrop"] == json!(false)
            && !painted(&shell.dump(), "merge-drag-gap");
        release_drag(&mut shell, outside);
        shell.next_frames(4);
        let unchanged = shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
            == json!([ws[2].id, ws[3].id, ws[4].id]);
        if !cleared || !unchanged {
            outside_ok = false;
            let _ = io
                .handle()
                .block_on(client.move_merge_entry(ws[2].id.clone(), MergePlace::Next));
            shell.wait(SETTLE, |d| {
                d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
            });
        }
    }

    let ws3_pt = center_of(&mut shell, &format!("card:{}", ws[3].id));
    begin_drag(&mut shell, ws3_pt, over_ws2);
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[3].id.clone()));
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id])
    });
    release_drag(&mut shell, over_ws2);
    shell.next_frames(5);
    let mid_drag_takeout_stayed_out =
        shell.dump()["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id]);
    if !mid_drag_takeout_stayed_out {
        let _ = io
            .handle()
            .block_on(client.take_out_merge_entry(ws[3].id.clone()));
    }
    let _ = io
        .handle()
        .block_on(client.join_merge_line(ws[3].id.clone(), MergePlace::Back, None));
    let _ = io
        .handle()
        .block_on(client.join_merge_line(ws[4].id.clone(), MergePlace::Back, None));
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
    });

    j.guard(
        "observed PR omits Detach, 6px slip does not join, 5px slip opens card, outside drops cancel, and mid-drag take-out stays out",
        obs_attach_only
            && slip6_did_not_join
            && slip5_not_lifted
            && slip5_opened
            && outside_ok
            && mid_drag_takeout_stayed_out,
        json!({
            "obsAttachOnly": obs_attach_only,
            "slip6NoJoin": slip6_did_not_join,
            "slip5NotLifted": slip5_not_lifted,
            "slip5Opened": slip5_opened,
            "outsideCancels": outside_ok,
            "midDragTakeOut": mid_drag_takeout_stayed_out,
        }),
    );

    j.step("recheck 1, 3, 4: scrolled Review drop + title bar cancel, scroll during drag agrees with drop, and open Lead panel cancels drag");
    io.handle().block_on(async {
        for idx in [0, 1, 5] {
            let _ = client
                .join_merge_line(ws[idx].id.clone(), MergePlace::Back, None)
                .await;
        }
        let _ = client
            .move_merge_entry(ws[0].id.clone(), MergePlace::Next)
            .await;
        let _ = client
            .move_merge_entry(
                ws[1].id.clone(),
                MergePlace::After {
                    workstream_id: ws[0].id.clone(),
                },
            )
            .await;
        let _ = client
            .move_merge_entry(
                ws[2].id.clone(),
                MergePlace::After {
                    workstream_id: ws[1].id.clone(),
                },
            )
            .await;
        let _ = client
            .move_merge_entry(
                ws[3].id.clone(),
                MergePlace::After {
                    workstream_id: ws[2].id.clone(),
                },
            )
            .await;
        let _ = client
            .move_merge_entry(
                ws[4].id.clone(),
                MergePlace::After {
                    workstream_id: ws[3].id.clone(),
                },
            )
            .await;
        let _ = client
            .move_merge_entry(ws[5].id.clone(), MergePlace::Back)
            .await;
    });
    let six_order = json!([ws[0].id, ws[1].id, ws[2].id, ws[3].id, ws[4].id, ws[5].id]);
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == six_order
    });
    shell.resize(1440.0, 620.0);
    shell.next_frames(4);

    let ws0_pt = center_of(&mut shell, &format!("card:{}", ws[0].id));
    let ws2_pt = center_of(&mut shell, &format!("card:{}", ws[2].id));
    begin_drag(&mut shell, ws0_pt, ws2_pt);
    let slot_before_scroll = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].as_u64();
    let rev_center = center_of(&mut shell, "column:review");
    dispatch_pointer(
        &mut shell,
        [PlatformInput::Scroll(ScrollEvent {
            position: rev_center,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-180.0))),
            ..Default::default()
        })],
    );
    shell.next_frames(4);
    let slot_after_scroll = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].as_u64();
    release_drag(&mut shell, ws2_pt);
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["pending"] == false
    });
    let landed_after_scroll = shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
        .as_array()
        .and_then(|arr| arr.iter().position(|v| v == &json!(ws[0].id)))
        .map(|i| i as u64);
    let scroll_during_drag_agrees = slot_after_scroll.is_some()
        && slot_after_scroll != slot_before_scroll
        && slot_after_scroll == landed_after_scroll;
    io.handle()
        .block_on(client.move_merge_entry(ws[0].id.clone(), MergePlace::Next))
        .expect("restore ws0 first");
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == six_order
    });

    let rev_center = center_of(&mut shell, "column:review");
    for _ in 0..3 {
        dispatch_pointer(
            &mut shell,
            [PlatformInput::Scroll(ScrollEvent {
                position: rev_center,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))),
                ..Default::default()
            })],
        );
    }
    shell.next_frames(4);
    let ws5_pt = center_of(&mut shell, &format!("card:{}", ws[5].id));
    let ws4_b = shell
        .bounds_of(&format!("card:{}", ws[4].id))
        .expect("ws4 bounds scrolled");
    let above_ws4 = point(
        ws4_b.origin.x + ws4_b.size.width * 0.5,
        ws4_b.origin.y + px(8.0),
    );
    begin_drag(&mut shell, ws5_pt, above_ws4);
    let scrolled_hover_ok = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"] == json!(4);
    release_drag(&mut shell, above_ws4);
    let (scrolled_drop_ok, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["pending"] == false
            && d["shell"]["board"]["mergeLine"]["inLine"]
                == json!([ws[0].id, ws[1].id, ws[2].id, ws[3].id, ws[5].id, ws[4].id])
    });

    let before_title_drop = shell.dump()["shell"]["board"]["mergeLine"]["inLine"].clone();
    let ws5_pt = center_of(&mut shell, &format!("card:{}", ws[5].id));
    let ws4_b = shell
        .bounds_of(&format!("card:{}", ws[4].id))
        .expect("ws4 bounds for title drop");
    let over_ws4 = point(
        ws4_b.origin.x + ws4_b.size.width * 0.5,
        ws4_b.origin.y + px(8.0),
    );
    let rev_b_scrolled = shell.bounds_of("column:review").expect("review bounds");
    let title_bar_73 = point(
        rev_b_scrolled.origin.x + rev_b_scrolled.size.width * 0.5,
        (rev_b_scrolled.origin.y - px(73.0)).max(px(4.0)),
    );
    begin_drag(&mut shell, ws5_pt, over_ws4);
    dispatch_pointer(
        &mut shell,
        [PlatformInput::MouseMove(MouseMoveEvent {
            position: title_bar_73,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })],
    );
    let title_bar_cleared = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null();
    release_drag(&mut shell, title_bar_73);
    shell.next_frames(4);
    let title_bar_cancelled = title_bar_cleared
        && shell.dump()["shell"]["board"]["mergeLine"]["inLine"] == before_title_drop;

    shell.resize(1440.0, 900.0);
    io.handle().block_on(async {
        for idx in [0, 1, 5] {
            let _ = client.take_out_merge_entry(ws[idx].id.clone()).await;
        }
    });
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
    });

    shell.nav(|n, window, cx| {
        if let Some(a) = n.lead_ask(cx) {
            a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
        }
    });
    shell.type_text("E2E_LEAD");
    shell.key("enter");
    shell.wait(Duration::from_secs(30), |d| {
        d["shell"]["lead"]["dock"] == "open" && painted(d, "lead-dock-panel")
    });
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == "closed" && painted(d, &format!("card:{}", ws[3].id))
    });
    let ws3_pt = center_of(&mut shell, &format!("card:{}", ws[3].id));
    let ws2_b = shell
        .bounds_of(&format!("card:{}", ws[2].id))
        .expect("ws2 bounds for lead overlay");
    let over_ws2 = point(
        ws2_b.origin.x + ws2_b.size.width * 0.5,
        ws2_b.origin.y + px(8.0),
    );
    begin_drag(&mut shell, ws3_pt, over_ws2);
    shell.chord("lead.open");
    shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == "open" && painted(d, "lead-dock-panel")
    });
    let over_lead = point(over_ws2.x + px(2.0), over_ws2.y + px(2.0));
    dispatch_pointer(
        &mut shell,
        [PlatformInput::MouseMove(MouseMoveEvent {
            position: over_lead,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })],
    );
    let lead_cleared = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null();
    release_drag(&mut shell, over_lead);
    shell.next_frames(4);
    let lead_panel_cancelled = lead_cleared
        && shell.dump()["shell"]["board"]["mergeLine"]["inLine"]
            == json!([ws[2].id, ws[3].id, ws[4].id]);
    if !lead_panel_cancelled {
        let _ = io
            .handle()
            .block_on(client.move_merge_entry(ws[2].id.clone(), MergePlace::Next));
    }
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == "closed"
            && d["shell"]["board"]["mergeLine"]["inLine"] == json!([ws[2].id, ws[3].id, ws[4].id])
    });

    j.guard(
        "scrolled drop works, title bar 73px above cancels, scroll during drag agrees with drop, and open Lead panel cancels",
        scrolled_hover_ok
            && scrolled_drop_ok
            && title_bar_cancelled
            && scroll_during_drag_agrees
            && lead_panel_cancelled,
        json!({
            "scrolledHover": scrolled_hover_ok,
            "scrolledDrop": scrolled_drop_ok,
            "titleBarCancelled": title_bar_cancelled,
            "scrollDuringDrag": scroll_during_drag_agrees,
            "leadPanelCancelled": lead_panel_cancelled,
        }),
    );

    j.step("Review scroll position resets on leaving the board or switching projects, with merge_line on and off");
    shell.resize(1440.0, 620.0);
    shell.next_frames(4);
    let other_repo = sandbox.fixture_repo("other-app", &[("README.md", "# other\n")]);
    let proj2 = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &other_repo));
    shell.wait(SETTLE, |d| painted(d, &format!("projects:{proj2}")));
    let review_col_pt = {
        let b = shell.bounds_of("column:review").expect("review col bounds");
        point(b.origin.x + b.size.width * 0.5, b.origin.y + px(140.0))
    };
    let scroll_review = |shell: &mut Shell| {
        dispatch_pointer(
            shell,
            [PlatformInput::Scroll(ScrollEvent {
                position: review_col_pt,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-220.0))),
                ..Default::default()
            })],
        );
        shell.next_frames(3);
    };
    let rev_on = column(&shell.dump(), "review");
    let first_on_id = rev_on[0].clone();
    let first_on_card = format!("card:{first_on_id}");
    let mid_on_card = format!("card:{}", rev_on[2]);
    let on_top_y = shell.bounds_of(&first_on_card).expect("on top y").origin.y;
    let on_mid_top_y = shell.bounds_of(&mid_on_card).expect("on mid y").origin.y;
    scroll_review(&mut shell);
    let d_on_scrolled = shell.dump();
    let on_scrolled = d_on_scrolled["shell"]["board"]["mergeLine"]["reviewScrollY"]
        .as_f64()
        .is_some_and(|y| y < -20.0)
        && shell
            .bounds_of(&mid_on_card)
            .is_some_and(|b| b.origin.y < on_mid_top_y - px(20.0));
    shell.click(&format!("workstreams:{first_on_id}"));
    shell.wait(SETTLE, |d| page(d) == "workstream");
    let p_back = project.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&p_back), cx));
    shell.wait(SETTLE, |d| page(d) == "board" && painted(d, &first_on_card));
    let d_on_returned = shell.dump();
    let on_reset_after_leave = d_on_returned["shell"]["board"]["mergeLine"]["reviewScrollY"]
        .as_f64()
        .is_some_and(|y| y.abs() < 1.0)
        && shell
            .bounds_of(&first_on_card)
            .is_some_and(|b| (f32::from(b.origin.y) - f32::from(on_top_y)).abs() < 2.0);
    scroll_review(&mut shell);
    let p2 = proj2.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&p2), cx));
    shell.wait(SETTLE, |d| d["shell"]["board"]["blank"].is_object());
    let on_reset_other_project = shell.dump()["shell"]["board"]["mergeLine"]["reviewScrollY"]
        .as_f64()
        .is_some_and(|y| y.abs() < 1.0);
    let p_back2 = project.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&p_back2), cx));
    shell.wait(SETTLE, |d| painted(d, &first_on_card));
    let on_reset_back_project = shell.dump()["shell"]["board"]["mergeLine"]["reviewScrollY"]
        .as_f64()
        .is_some_and(|y| y.abs() < 1.0)
        && shell
            .bounds_of(&first_on_card)
            .is_some_and(|b| (f32::from(b.origin.y) - f32::from(on_top_y)).abs() < 2.0);

    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: false,
            ..TestMergeState::default()
        }),
    );
    let rev_off = column(&shell.dump(), "review");
    let first_off_id = rev_off[0].clone();
    let first_off_card = format!("card:{first_off_id}");
    let mid_off_card = format!("card:{}", rev_off[2]);
    let off_top_y = shell
        .bounds_of(&first_off_card)
        .expect("off top y")
        .origin
        .y;
    let off_mid_top_y = shell.bounds_of(&mid_off_card).expect("off mid y").origin.y;
    scroll_review(&mut shell);
    let off_scrolled = shell
        .bounds_of(&mid_off_card)
        .is_some_and(|b| b.origin.y < off_mid_top_y - px(20.0));
    shell.click(&format!("workstreams:{first_off_id}"));
    shell.wait(SETTLE, |d| page(d) == "workstream");
    let p_back3 = project.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&p_back3), cx));
    shell.wait(SETTLE, |d| {
        page(d) == "board" && painted(d, &first_off_card)
    });
    let off_reset_after_leave = shell
        .bounds_of(&first_off_card)
        .is_some_and(|b| (f32::from(b.origin.y) - f32::from(off_top_y)).abs() < 2.0);
    scroll_review(&mut shell);
    let p2_off = proj2.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&p2_off), cx));
    shell.wait(SETTLE, |d| d["shell"]["board"]["blank"].is_object());
    let p_back4 = project.clone();
    shell.nav(move |n, _, cx| n.go(Route::project(&p_back4), cx));
    shell.wait(SETTLE, |d| painted(d, &first_off_card));
    let off_reset_after_switch = shell
        .bounds_of(&first_off_card)
        .is_some_and(|b| (f32::from(b.origin.y) - f32::from(off_top_y)).abs() < 2.0);
    seed_merge_state(&mut shell, None);
    shell.nav(|n, _, cx| {
        n.board.read(cx).set_scroll_offsets(0.0, 0.0);
    });
    shell.resize(1440.0, 900.0);
    shell.next_frames(4);
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["enabled"] == true
            && painted(d, &format!("card:{}", ws[6].id))
    });
    j.guard(
        "Review scroll resets after leaving the board or switching projects, with merge_line on and off",
        on_scrolled
            && on_reset_after_leave
            && on_reset_other_project
            && on_reset_back_project
            && off_scrolled
            && off_reset_after_leave
            && off_reset_after_switch,
        json!({
            "onScrolled": on_scrolled,
            "onResetAfterLeave": on_reset_after_leave,
            "onResetOtherProject": on_reset_other_project,
            "onResetBackProject": on_reset_back_project,
            "offScrolled": off_scrolled,
            "offResetAfterLeave": off_reset_after_leave,
            "offResetAfterSwitch": off_reset_after_switch,
        }),
    );

    j.step("live engine: plain click opens workstream, Merge joins the line, shows place pill, and Take out removes it");
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        settings.git.automerge = true;
        client
            .set_app_settings(settings)
            .await
            .expect("set_app_settings");
    });
    shell.click(&format!("card:{}", ws[6].id));
    let (auto_wording_ok, d_auto) = shell.wait(Duration::from_secs(5), |d| {
        page(d) == "workstream"
            && d["shell"]["changes"]["pr"]["merge"]["can"] == true
            && d["shell"]["changes"]["pr"]["merge"]["label"] == "Merge"
            && d["shell"]["changes"]["pr"]["merge"]["queues"] == false
            && !d["shell"]["changes"]["pr"]["merge"]["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("GitHub")
    });
    open_pr(
        &gh.state,
        "gift-cards",
        FakePr {
            base: "main",
            merge_state: "BEHIND",
            review_decision: "APPROVED",
            checks: passing_ci(),
            ..FakePr::new(418, "OPEN")
        },
    );
    io.handle()
        .block_on(client.attach_workstream_pr(ws[6].id.clone(), 418))
        .expect("refresh behind pr");
    let (behind_can_join, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["changes"]["pr"]["merge"]["can"] == true
            && d["shell"]["changes"]["pr"]["merge"]["label"] == "Merge"
    });
    open_pr(&gh.state, "gift-cards", not_yet_pr(418, "main"));
    io.handle()
        .block_on(client.attach_workstream_pr(ws[6].id.clone(), 418))
        .expect("refresh ws6 pr");
    let (opened_ws, _) = shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && painted(d, "changes-pr-merge")
            && d["shell"]["changes"]["pr"]["merge"]["can"] == true
    });
    shell.click("changes-pr-merge");
    let (squash_shown, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
    shell.click("changes-pr-merge:squash");
    let (joined_ws, d_in_line) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["merge"]["inLine"] == json!("Queue 4")
    });
    shell.click("changes-pr-merge");
    let (in_line_menu, _) = shell.wait(SETTLE, |d| {
        painted(d, "changes-pr-merge:next") && painted(d, "changes-pr-merge:take-out")
    });
    shell.click("changes-pr-merge:take-out");
    let (taken_out_ws, _) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["merge"]["inLine"].is_null()
    });
    j.guard(
        "plain click opens workstream, automerge wording/behind-base join work, and live Merge joins and takes out",
        auto_wording_ok
            && behind_can_join
            && opened_ws
            && squash_shown
            && joined_ws
            && in_line_menu
            && taken_out_ws,
        json!({
            "autoWordingOk": auto_wording_ok,
            "autoLabel": d_auto["shell"]["changes"]["pr"]["merge"]["label"],
            "behindCanJoin": behind_can_join,
            "joinedLabel": d_in_line["shell"]["changes"]["pr"]["merge"]["inLine"],
            "inLineMenu": in_line_menu,
            "takenOut": taken_out_ws,
        }),
    );

    j.step("live engine: Project Settings shows Check script and reads/saves Default merge method");
    let proj_for_settings = project.clone();
    shell.nav(move |n, window, cx| {
        n.go(Route::project(&proj_for_settings), cx);
        n.project_settings(&proj_for_settings, window, cx);
    });
    let (settings_open, d_set) = shell.wait(SETTLE, |d| {
        painted(d, "psettings-script:check") && painted(d, "psettings-nav:merge")
    });
    shell.click("psettings-nav:merge");
    let (merge_tab, _) = shell.wait(SETTLE, |d| {
        painted(d, "psettings-merge")
            && d["shell"]["projectSettings"]["mergeMethod"]["value"] == json!("squash")
    });
    shell.click("psettings-merge:method:rebase");
    let (method_saved, _) = shell.wait(SETTLE, |d| {
        d["shell"]["projectSettings"]["mergeMethod"]["value"] == json!("rebase")
    });
    shell.key("escape");
    let persisted = io
        .handle()
        .block_on(client.get_merge_method(project.clone()))
        .ok();
    j.guard(
        "Check script renders and Default merge method saves to the live server",
        settings_open && merge_tab && method_saved && persisted == Some(MergeMethod::Rebase),
        json!({
            "hasCheck": painted(&d_set, "psettings-script:check"),
            "mergeTab": merge_tab,
            "persisted": persisted,
        }),
    );

    j.step("live engine: Checking group, checking menu/drag lock, MERGE filter, NeedsOk in Waiting, and approve to Merging and Merged");
    io.handle().block_on(async {
        client
            .set_merge_method(project.clone(), MergeMethod::Squash)
            .await
            .expect("restore squash");
        client
            .set_scripts(
                project.clone(),
                ScriptSettings {
                    check: Some(LIVE_CHECK.to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("set check script");
        for idx in [2, 3, 4] {
            let _ = client.take_out_merge_entry(ws[idx].id.clone()).await;
        }
    });
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
    });
    let hold_check = gh.repo.with_file_name("hold-check");
    std::fs::write(&hold_check, "1").expect("create hold-check");
    let count_415_look = || {
        std::fs::read_to_string(gh.state.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("-F number=415 -f target=refs/heads/main"))
            .count()
    };
    let looks_before_415 = count_415_look();
    io.handle().block_on(async {
        client
            .join_merge_line(ws[0].id.clone(), MergePlace::Back, None)
            .await
            .expect("join ws0");
        client
            .join_merge_line(ws[1].id.clone(), MergePlace::Back, None)
            .await
            .expect("join ws1");
    });
    let deadline_415 = Instant::now() + SETTLE;
    while count_415_look() <= looks_before_415 && Instant::now() < deadline_415 {
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::sleep(Duration::from_millis(150));
    open_pr(&gh.state, "cart-totals", ready_pr(412, "main"));
    open_pr(&gh.state, "saved-addresses", ready_pr(415, "main"));
    io.handle()
        .block_on(client.move_merge_entry(ws[1].id.clone(), MergePlace::Back))
        .expect("nudge ws1");
    let (live_checking, d_chk_chips) = shell.wait(SETTLE, |d| {
        painted(d, &format!("sidebar-chip:{}:CHECKING 1", ws[0].id))
            && painted(d, &format!("sidebar-chip:{}:CHECKING 2", ws[1].id))
    });
    let live_checking_badges = live_checking
        && painted(&d_chk_chips, &format!("merge-number:{}:1", ws[0].id))
        && painted(&d_chk_chips, &format!("merge-number:{}:2", ws[1].id));
    shell.right_click(&format!("card:{}", ws[0].id));
    let (chk_menu, d_chk) = shell.wait(SETTLE, |d| painted(d, "menu:merge-take-out"));
    let chk_only_take_out =
        chk_menu && !painted(&d_chk, "menu:merge-next") && !painted(&d_chk, "menu:merge-join");
    shell.key("escape");
    let c0_pt = center_of(&mut shell, &format!("card:{}", ws[0].id));
    let c2_pt = center_of(&mut shell, &format!("card:{}", ws[2].id));
    begin_drag(&mut shell, c0_pt, c2_pt);
    let chk_drag_ignored = shell.dump()["shell"]["board"]["mergeLine"]["dragging"].is_null();
    release_drag(&mut shell, c2_pt);

    let filter_clicked = shell.click("projects-filter");
    let (has_merge_filter, _) = shell.wait(SETTLE, |d| painted(d, "menu:filter:merge"));
    shell.nav(|n, _, cx| n.board.update(cx, |_, cx| cx.notify()));
    let menu_kept = painted(&shell.dump(), "menu:filter:merge");
    let merge_picked = shell.click("menu:filter:merge");
    let (bar_shown, d_filt) = shell.wait(SETTLE, |d| painted(d, "projects-filter-bar"));
    let kept_in_line = painted(&d_filt, &format!("workstreams:{}", ws[0].id));
    let hid_non_member = !painted(&d_filt, &format!("workstreams:{}", ws[6].id));
    shell.click("projects-filter-clear");
    shell.wait(SETTLE, |d| !painted(d, "projects-filter-bar"));

    std::fs::remove_file(&hold_check).expect("release hold-check");
    let (live_needs_ok, d_ok) = shell.wait(SETTLE, |d| {
        column(d, "waiting") == vec![ws[0].id.clone(), ws[1].id.clone()]
            && painted(d, &format!("card-merge-ok:{}", ws[0].id))
            && painted(d, &format!("merge-number:{}:1", ws[0].id))
            && painted(d, &format!("merge-number:{}:2", ws[1].id))
    });
    let one_button = !painted(&d_ok, &format!("card-merge-ok:{}", ws[1].id));
    let sidebar_asks_merge = sidebar_line(&d_ok, &ws[0].id).as_deref() == Some("Merge")
        && sidebar_line(&d_ok, &ws[1].id).as_deref() == Some("Merge");

    let merge_ok_id = format!("card-merge-ok:{}", ws[0].id);
    shell.right_click(&merge_ok_id);
    let (merge_right_click_menu, _) = shell.wait(Duration::from_secs(2), |d| {
        painted(d, "menu:merge-take-out")
    });
    shell.key("escape");
    shell.next_frames(2);
    j.guard(
        "right-clicking slanted Merge opens the card's context menu",
        merge_right_click_menu,
        json!({ "menu": merge_right_click_menu }),
    );

    let key_press = |shell: &mut Shell, ks: &str| {
        let os = if cfg!(target_os = "macos") {
            gpui::OperatingSystem::Mac
        } else {
            gpui::OperatingSystem::Linux
        };
        let key = gpui::Keystroke::parse_with_os(ks, os).expect("keystroke");
        dispatch_pointer(
            shell,
            [
                PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: key.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke: key }),
            ],
        );
    };
    let stops = column(&d_ok, "review").len() + column(&d_ok, "waiting").len();
    let mut tab_triggered_merge = false;
    for step in 1..=stops {
        shell.nav(|n, window, cx| {
            if let Some(a) = n.lead_ask(cx) {
                a.read(cx).input.read(cx).focus_handle(cx).focus(window, cx);
            }
        });
        shell.next_frames(2);
        for _ in 0..step {
            key_press(&mut shell, "shift-tab");
        }
        key_press(&mut shell, "enter");
        shell.next_frames(3);
        if page(&shell.dump()) != "board" {
            let proj_back = project.clone();
            shell.nav(move |n, _, cx| n.go(Route::project(&proj_back), cx));
            shell.wait(SETTLE, |d| page(d) == "board");
            shell.next_frames(2);
        } else {
            let _ = shell.wait(Duration::from_millis(400), |d| {
                column(d, "waiting") != vec![ws[0].id.clone(), ws[1].id.clone()]
                    || !painted(d, &merge_ok_id)
            });
        }
        let d_tab = shell.dump();
        if column(&d_tab, "waiting") != vec![ws[0].id.clone(), ws[1].id.clone()]
            || !painted(&d_tab, &merge_ok_id)
            || !fake_gh::merges(&gh.state).is_empty()
        {
            tab_triggered_merge = true;
            break;
        }
    }
    j.guard(
        "Shift+Tab then Enter from Ask the Lead cannot reach or trigger Merge on a board card",
        !tab_triggered_merge,
        json!({ "stillWaiting": !tab_triggered_merge }),
    );

    std::fs::write(gh.state.join(fake_gh::DROP_AFTER), "412").expect("hold merging on #412");
    shell.click(&merge_ok_id);
    let (live_merging, _) = shell.wait(SETTLE, |d| {
        column(d, "waiting").is_empty()
            && painted(d, &format!("sidebar-chip:{}:MERGING 1", ws[0].id))
    });
    let (live_merged, d_merged) = shell.wait(Duration::from_secs(60), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
            && fake_gh::merges(&gh.state).len() == 2
            && column(d, "merged").len() >= 2
    });
    let merged_newest_first =
        column(&d_merged, "merged")[..2] == [ws[1].id.clone(), ws[0].id.clone()];
    j.guard(
        "live Checking, checking menu/drag lock, MERGE filter, NeedsOk, Merging, and Merged newest-first all work",
        live_checking_badges
            && chk_only_take_out
            && chk_drag_ignored
            && filter_clicked
            && has_merge_filter
            && menu_kept
            && merge_picked
            && bar_shown
            && kept_in_line
            && hid_non_member
            && live_needs_ok
            && one_button
            && sidebar_asks_merge
            && live_merging
            && live_merged
            && merged_newest_first,
        json!({
            "checking": live_checking,
            "chkOnlyTakeOut": chk_only_take_out,
            "chkDragIgnored": chk_drag_ignored,
            "mergeFilter": {
                "clicked": filter_clicked,
                "menuOpened": has_merge_filter,
                "menuKept": menu_kept,
                "picked": merge_picked,
                "barShown": bar_shown,
                "queuedListed": kept_in_line,
                "otherHidden": hid_non_member,
            },
            "needsOk": live_needs_ok && one_button && sidebar_asks_merge,
            "merging": live_merging,
            "merges": fake_gh::merges(&gh.state),
        }),
    );

    j.step("live engine: Failed check, Blocked review, Stopped on broken target, and live Resume");
    open_pr(&gh.state, "checkout-retries", ready_pr(421, "main"));
    open_pr(
        &gh.state,
        "gift-cards",
        FakePr {
            base: "main",
            merge_state: "BLOCKED",
            review_decision: "REVIEW_REQUIRED",
            ..FakePr::new(418, "OPEN")
        },
    );
    io.handle().block_on(async {
        client
            .join_merge_line(ws[5].id.clone(), MergePlace::Back, None)
            .await
            .expect("join bad ws5");
        client
            .join_merge_line(ws[6].id.clone(), MergePlace::Back, None)
            .await
            .expect("join blocked ws6");
    });
    let (live_failed_and_blocked, _) = shell.wait(Duration::from_secs(60), |d| {
        painted(d, &format!("sidebar-chip:{}:FAILED", ws[5].id))
            && d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
    });

    open_pr(&gh.state, "guest-checkout", ready_pr(420, "main"));
    io.handle().block_on(async {
        client
            .join_merge_line(ws[2].id.clone(), MergePlace::Back, None)
            .await
            .expect("join ws2");
        client
            .join_merge_line(ws[3].id.clone(), MergePlace::Back, None)
            .await
            .expect("join ws3");
    });
    let (ws2_ready, _) = shell.wait(SETTLE, |d| {
        painted(d, &format!("card-merge-ok:{}", ws[2].id))
    });
    let bad_aside = gh.aside(&sandbox, &[("bad", "breaks main\n")]);
    std::fs::write(gh.state.join(fake_gh::PUSH_FIRST), bad_aside).expect("push bad to main");
    open_pr(&gh.state, "order-history", ready_pr(417, "main"));
    shell.click(&format!("card-merge-ok:{}", ws[2].id));
    let resume_btn = format!("card-merge-resume:{}", ws[3].id);
    let target_detail_btn = format!("card-merge-detail:{}", ws[3].id);
    let (live_stopped, d_stopped) = shell.wait(Duration::from_secs(60), |d| {
        painted(d, &target_detail_btn)
            && !painted(d, &resume_btn)
            && painted(d, &format!("sidebar-chip:{}:NEEDS YOU", ws[3].id))
    });
    let stopped_asks_resume = sidebar_line(&d_stopped, &ws[3].id).as_deref() == Some("Resume");
    shell.click(&target_detail_btn);
    let (target_panel_live, _) = shell.wait(SETTLE, |d| {
        painted(d, "merge-detail") && painted(d, "merge-detail-resume")
    });
    gh.remove_from_main(&sandbox, "bad");
    shell.click("merge-detail-resume");
    let (live_resumed, _) = shell.wait(Duration::from_secs(60), |d| {
        !painted(d, "merge-detail")
            && !painted(d, &target_detail_btn)
            && painted(d, &format!("card-merge-ok:{}", ws[3].id))
    });
    j.guard(
        "live Failed, Blocked, Stopped, and Resume all work against the real engine",
        live_failed_and_blocked
            && ws2_ready
            && live_stopped
            && target_panel_live
            && stopped_asks_resume
            && live_resumed,
        json!({
            "failedAndBlocked": live_failed_and_blocked,
            "stopped": live_stopped && target_panel_live,
            "stoppedAsksResume": stopped_asks_resume,
            "resumed": live_resumed,
        }),
    );

    j.step("live engine: check_changed shows whole multi-line command, Resume approval guard, outdated refresh, and live Resume");
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[3].id.clone()));
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
    });
    let ran_log = gh.repo.with_file_name("check-changed-ran.log");
    let cmd1 = if cfg!(windows) {
        "Add-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" step1\nAdd-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" step2\nAdd-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" step3"
    } else {
        "echo step1 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\"\necho step2 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\"\necho step3 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\""
    };
    let cmd2 = if cfg!(windows) {
        "Add-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" next1\nAdd-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" next2\nAdd-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" next3"
    } else {
        "echo next1 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\"\necho next2 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\"\necho next3 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\""
    };
    let cmd3 = if cfg!(windows) {
        "Add-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" last1\nAdd-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" last2\nAdd-Content \"$env:HL_PROJECT_PATH/../check-changed-ran.log\" last3"
    } else {
        "echo last1 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\"\necho last2 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\"\necho last3 >> \"$HL_PROJECT_PATH/../check-changed-ran.log\""
    };
    gh.settings(Some(cmd1));
    io.handle()
        .block_on(client.join_merge_line(ws[3].id.clone(), MergePlace::Back, None))
        .expect("join ws3 for check_changed");
    let detail_key = format!("card-merge-stop-detail:{}", ws[3].id);
    let (cc_shown, d_cc1) = shell.wait(Duration::from_secs(30), |d| {
        painted(d, &detail_key)
            && painted(d, &resume_btn)
            && d["shell"]["board"]["mergeLine"]["stopDetail"] == json!(cmd1)
            && d["shell"]["board"]["mergeLine"]["stopApproval"].is_string()
    });
    let detail_bounds = shell.bounds_of(&detail_key);
    let card_bounds = shell.bounds_of(&format!("card:{}", ws[3].id));
    let detail_multiline_fit = detail_bounds.zip(card_bounds).is_some_and(|(d, c)| {
        d.size.height >= px(36.0)
            && d.origin.x + d.size.width <= c.origin.x + c.size.width + px(1.0)
    });
    let tok1 = d_cc1["shell"]["board"]["mergeLine"]["stopApproval"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let stale_line_tok1 = io
        .handle()
        .block_on(client.list_merge_lines(project.clone()))
        .expect("list merge lines tok1")
        .into_iter()
        .find(|l| l.target == "main")
        .expect("main line tok1");
    let nothing_ran_before_approve = !ran_log.exists();

    gh.settings(Some(cmd2));
    let resume_pt = center_of(&mut shell, &resume_btn);
    dispatch_pointer(
        &mut shell,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: resume_pt,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: resume_pt,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
        ],
    );
    let _ = io.handle().block_on(client.resume_merge_line(
        project.clone(),
        "main".to_string(),
        Some(MergeApproval(tok1.clone())),
    ));
    let (cc_changed_mid_click, d_cc2) = shell.wait(Duration::from_secs(30), |d| {
        d["shell"]["board"]["mergeLine"]["stopDetail"] == json!(cmd2)
            && d["shell"]["board"]["mergeLine"]["stopApproval"]
                .as_str()
                .is_some_and(|t| !t.is_empty() && t != tok1)
    });
    let tok2 = d_cc2["shell"]["board"]["mergeLine"]["stopApproval"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let resume_still_under_ptr = shell
        .bounds_of(&resume_btn)
        .is_some_and(|b| b.contains(&resume_pt));
    release_drag(&mut shell, resume_pt);
    shell.next_frames(4);
    std::thread::sleep(Duration::from_millis(200));
    let release_approved_nothing = resume_still_under_ptr
        && shell.dump()["shell"]["board"]["mergeLine"]["stopDetail"] == json!(cmd2)
        && !ran_log.exists();

    let stale_apply = stale_line_tok1;
    shell.nav(move |n, _, cx| {
        n.services
            .merge_lines
            .update(cx, |ml, cx| ml.apply_line(stale_apply, cx));
    });
    let (stale_seeded, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["stopApproval"] == json!(tok1)
    });
    shell.click(&resume_btn);
    let (outdated_refreshed, _) = shell.wait(Duration::from_secs(15), |d| {
        d["shell"]["board"]["mergeLine"]["stopDetail"] == json!(cmd2)
            && d["shell"]["board"]["mergeLine"]["stopApproval"] == json!(tok2)
            && !ran_log.exists()
    });

    shell.right_click(&format!("card:{}", ws[3].id));
    shell.wait(SETTLE, |d| painted(d, "menu:merge-resume"));
    gh.settings(Some(cmd3));
    let _ = io.handle().block_on(client.resume_merge_line(
        project.clone(),
        "main".to_string(),
        Some(MergeApproval(tok2.clone())),
    ));
    let (cc_changed_under_open_menu, d_cc3) = shell.wait(Duration::from_secs(30), |d| {
        d["shell"]["board"]["mergeLine"]["stopDetail"] == json!(cmd3)
            && d["shell"]["board"]["mergeLine"]["stopApproval"]
                .as_str()
                .is_some_and(|t| !t.is_empty() && t != tok2)
    });
    let tok3 = d_cc3["shell"]["board"]["mergeLine"]["stopApproval"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    shell.click("menu:merge-resume");
    shell.next_frames(4);
    std::thread::sleep(Duration::from_millis(200));
    let open_menu_approved_nothing = shell.dump()["shell"]["board"]["mergeLine"]["stopDetail"]
        == json!(cmd3)
        && shell.dump()["shell"]["board"]["mergeLine"]["stopApproval"] == json!(tok3)
        && !ran_log.exists();

    shell.right_click(&format!("card:{}", ws[3].id));
    shell.wait(SETTLE, |d| painted(d, "menu:merge-resume"));
    shell.click("menu:merge-resume");
    let (cc_resumed_and_ran, _) = shell.wait(Duration::from_secs(60), |d| {
        !painted(d, &resume_btn) && painted(d, &format!("card-merge-ok:{}", ws[3].id))
    });
    let ran_lines: Vec<String> = std::fs::read_to_string(&ran_log)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .collect();
    let ran_exact_cmd3 = ran_lines == ["last1", "last2", "last3"];
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                check: Some(LIVE_CHECK.to_string()),
                ..Default::default()
            },
        ))
        .expect("restore live check");
    j.guard(
        "check_changed shows full multi-line command, guards Resume and open menu between changes, refreshes on outdated approval, and runs approved command",
        cc_shown
            && detail_multiline_fit
            && nothing_ran_before_approve
            && cc_changed_mid_click
            && release_approved_nothing
            && stale_seeded
            && outdated_refreshed
            && cc_changed_under_open_menu
            && open_menu_approved_nothing
            && cc_resumed_and_ran
            && ran_exact_cmd3,
        json!({
            "ccShown": cc_shown,
            "detailMultilineFit": detail_multiline_fit,
            "nothingRanBeforeApprove": nothing_ran_before_approve,
            "ccChangedMidClick": cc_changed_mid_click,
            "releaseApprovedNothing": release_approved_nothing,
            "staleSeeded": stale_seeded,
            "outdatedRefreshed": outdated_refreshed,
            "ccChangedUnderOpenMenu": cc_changed_under_open_menu,
            "openMenuApprovedNothing": open_menu_approved_nothing,
            "ccResumedAndRan": cc_resumed_and_ran,
            "ranLines": ran_lines,
        }),
    );

    j.step("live engine: editing Setup in Project Settings never approves a changed Check, while editing Check approves it");
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[3].id.clone()));
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
    });
    let settings_ran_log = gh.repo.with_file_name("settings-check-ran.log");
    let log_cmd = |tag: &str| {
        if cfg!(windows) {
            format!("Add-Content \"$env:HL_PROJECT_PATH/../settings-check-ran.log\" {tag}")
        } else {
            format!("echo {tag} >> \"$HL_PROJECT_PATH/../settings-check-ran.log\"")
        }
    };
    let (cmd_a, cmd_b, cmd_c) = (log_cmd("cmd_a"), log_cmd("cmd_b"), log_cmd("cmd_c"));
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                check: Some(cmd_a),
                ..Default::default()
            },
        ))
        .expect("approve cmd_a");
    gh.settings(Some(&cmd_b));

    let p_set = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&p_set, window, cx));
    shell.wait(SETTLE, |d| {
        painted(d, "psettings-script:setup")
            && d["shell"]["projectSettings"]["scripts"]["saved"]["check"] == json!(cmd_b)
    });
    shell.click("psettings-script:setup");
    shell.type_text("echo setup");
    let (setup_autosaved, _) = shell.wait(SETTLE, |d| {
        d["shell"]["projectSettings"]["scripts"]["status"] == json!("saved")
            && d["shell"]["projectSettings"]["scripts"]["saved"]["setup"] == json!("echo setup")
            && d["shell"]["projectSettings"]["scripts"]["saved"]["check"] == json!(cmd_b)
    });
    shell.type_text(" && true");
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["projectSettings"].is_null());
    let (flush_saved_setup, _) = shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.get_scripts(project.clone()))
            .is_ok_and(|s| s.setup == "echo setup && true" && s.check.as_deref() == Some(&cmd_b))
    });

    io.handle()
        .block_on(client.join_merge_line(ws[3].id.clone(), MergePlace::Back, None))
        .expect("join ws3 after editing setup");
    let (setup_edit_settled, d_after_setup) = shell.wait(Duration::from_secs(30), |d| {
        (painted(d, &resume_btn) && d["shell"]["board"]["mergeLine"]["stopDetail"] == json!(cmd_b))
            || painted(d, &format!("card-merge-ok:{}", ws[3].id))
    });
    let setup_edit_still_stopped = setup_edit_settled
        && painted(&d_after_setup, &resume_btn)
        && d_after_setup["shell"]["board"]["mergeLine"]["stopDetail"] == json!(cmd_b);
    let setup_edit_ran_nothing = !settings_ran_log.exists();

    let p_set2 = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&p_set2, window, cx));
    shell.wait(SETTLE, |d| {
        painted(d, "psettings-scripts")
            && d["shell"]["projectSettings"]["scripts"]["saved"]["check"] == json!(cmd_b)
    });
    let scripts_b = shell
        .bounds_of("psettings-scripts")
        .expect("psettings-scripts bounds");
    dispatch_pointer(
        &mut shell,
        [PlatformInput::Scroll(ScrollEvent {
            position: point(
                scripts_b.origin.x + scripts_b.size.width * 0.5,
                scripts_b.origin.y + px(200.0),
            ),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-360.0))),
            ..Default::default()
        })],
    );
    shell.wait(SETTLE, |d| painted(d, "psettings-script:check"));
    shell.click("psettings-script:check");
    shell.key(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    shell.type_text(&cmd_c);
    let (check_edit_saved, _) = shell.wait(SETTLE, |d| {
        d["shell"]["projectSettings"]["scripts"]["status"] == json!("saved")
            && d["shell"]["projectSettings"]["scripts"]["saved"]["check"] == json!(cmd_c)
    });
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["projectSettings"].is_null());
    let (check_edit_approved_and_passed, _) = shell.wait(Duration::from_secs(60), |d| {
        !painted(d, &resume_btn) && painted(d, &format!("card-merge-ok:{}", ws[3].id))
    });
    let settings_ran_lines: Vec<String> = std::fs::read_to_string(&settings_ran_log)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .collect();
    let ran_only_cmd_c = settings_ran_lines == ["cmd_c"];
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                check: Some(LIVE_CHECK.to_string()),
                ..Default::default()
            },
        ))
        .expect("restore live check after settings proof");
    j.guard(
        "editing Setup leaves changed Check unapproved on both autosave and close flush, while editing Check approves and runs it",
        setup_autosaved
            && flush_saved_setup
            && setup_edit_still_stopped
            && setup_edit_ran_nothing
            && check_edit_saved
            && check_edit_approved_and_passed
            && ran_only_cmd_c,
        json!({
            "setupAutosaved": setup_autosaved,
            "flushSavedSetup": flush_saved_setup,
            "setupEditStillStopped": setup_edit_still_stopped,
            "setupEditRanNothing": setup_edit_ran_nothing,
            "checkEditSaved": check_edit_saved,
            "checkEditApprovedAndPassed": check_edit_approved_and_passed,
            "settingsRanLines": settings_ran_lines,
        }),
    );

    j.step("regressions 3, 6, 9: waiting question beats Merged, stale Merged PR ignored, OK button checks approval token, GithubQueue falls back only for github_queue");
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[3].id.clone()));
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
    });

    goal_stub::control(&sandbox, "ask", "");
    let asking_session = io.handle().block_on(async {
        let (session, _, _, events) = client
            .start_stage_session_stream(
                ws[0].id.clone(),
                Stage::General,
                "E2E_ASK".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..Default::default()
                },
            )
            .await
            .expect("start_stage_session");
        j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        )
        .await
        .expect("launch_and_converse");
        drop(events);
        session.id
    });
    let (question_beats_merged, _) = shell.wait(Duration::from_secs(10), |d| {
        column(d, "waiting").contains(&ws[0].id)
    });
    goal_stub::clear(&sandbox, "ask");
    let _ = io.handle().block_on(client.kill_session(asking_session));

    open_pr(&gh.state, "search-filters", ready_pr(409, "order-history"));
    io.handle()
        .block_on(client.attach_workstream_pr(ws[4].id.clone(), 409))
        .expect("refresh ws4 pr");
    shell.click(&format!("workstreams:{}", ws[4].id));
    shell.wait(SETTLE, |d| {
        page(d) == "workstream" && d["shell"]["changes"]["pr"]["merge"]["can"] == true
    });
    let merges_before_non_queue = fake_gh::merges(&gh.state).len();
    shell.click("changes-pr-merge");
    shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
    shell.click("changes-pr-merge:squash");
    let (other_refusal_no_fallback, _) = shell.wait(SETTLE, |d| {
        painted(d, "changes-pr-merge-error")
            && fake_gh::merges(&gh.state).len() == merges_before_non_queue
    });

    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[6].id.clone()));
    shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.list_merge_lines(project.clone()))
            .is_ok_and(|lines| {
                !lines.iter().any(|l| {
                    l.in_line
                        .iter()
                        .chain(&l.out)
                        .any(|e| e.workstream_id == ws[6].id)
                })
            })
    });

    open_pr(
        &gh.state,
        "gift-cards",
        FakePr {
            github_queue: true,
            ..ready_pr(418, "main")
        },
    );
    io.handle()
        .block_on(client.attach_workstream_pr(ws[6].id.clone(), 418))
        .expect("refresh github_queue pr");
    shell.click(&format!("workstreams:{}", ws[6].id));
    shell.wait(SETTLE, |d| {
        page(d) == "workstream"
            && d["shell"]["changes"]["pr"]["number"] == 418
            && d["shell"]["changes"]["pr"]["merge"]["can"] == true
    });
    shell.next_frames(3);
    for _ in 0..3 {
        if !painted(&shell.dump(), "changes-pr-merge:squash") {
            shell.click("changes-pr-merge");
            shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
        }
        shell.click("changes-pr-merge:squash");
        if shell.dump()["shell"]["changes"]["pr"]["merging"] == true
            || !fake_gh::merges(&gh.state)
                .iter()
                .all(|m| m != "#418 --squash main")
        {
            break;
        }
    }
    let proj_away = project.clone();
    shell.nav(move |n, _, cx| {
        n.changes = None;
        n.go(Route::project(&proj_away), cx);
    });
    let (github_queue_fell_back, _) = shell.wait(SETTLE, |_| {
        fake_gh::merges(&gh.state)
            .iter()
            .any(|m| m == "#418 --squash main")
    });
    shell.wait(SETTLE, |d| painted(d, &format!("card:{}", ws[4].id)));

    io.handle().block_on(async {
        client
            .detach_workstream_pr(ws[0].id.clone())
            .await
            .expect("detach ws0 pr");
    });
    sandbox.git(&ws[0].worktree, &["switch", "-c", "next-work"]);
    std::fs::write(ws[0].worktree.join("next.txt"), "new work\n").expect("write next.txt");
    sandbox.git(&ws[0].worktree, &["add", "next.txt"]);
    sandbox.git(
        &ws[0].worktree,
        &["commit", "--quiet", "--message", "Next work"],
    );
    let _ = io
        .handle()
        .block_on(client.workstream_pr_status(ws[0].id.clone()));

    io.handle().block_on(async {
        client
            .detach_workstream_pr(ws[2].id.clone())
            .await
            .expect("detach ws2 pr");
    });
    open_pr(&gh.state, "guest-checkout", FakePr::new(419, "CLOSED"));
    let _ = io
        .handle()
        .block_on(client.workstream_pr_status(ws[2].id.clone()));
    shell.nav(|n, _, cx| n.services.workstreams.update(cx, |q, cx| q.invalidate(cx)));
    shell.next_frames(4);

    let now_r = now_ms();
    let mut stale_merged_line = sample_needs_ok_line(&project, &ws, now_r);
    stale_merged_line
        .in_line
        .retain(|e| e.workstream_id != ws[4].id && e.workstream_id != ws[2].id);
    for (idx, pr_num) in [(4usize, 400u32), (0, 412), (2, 420)] {
        stale_merged_line.out.push(MergeEntry {
            workstream_id: ws[idx].id.clone(),
            title: ws[idx].title.clone(),
            pr_number: pr_num,
            pr_url: format!("https://github.com/e2e/demo/pull/{pr_num}"),
            method: MergeMethod::Squash,
            state: MergeEntryState::Merged {
                at: now_r - 60_000.0,
            },
            group_id: None,
            stacked_on: None,
            places: MergePlaces::default(),
            agent_fixing_since: None,
            github_checks_pending: false,
            last_failure: None,
        });
    }
    let mut no_pr_merged_line = stale_merged_line.clone();
    no_pr_merged_line
        .in_line
        .retain(|e| e.workstream_id != ws[0].id);
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![no_pr_merged_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let d_no_pr = shell.dump();
    let switched_branch_implementing = column(&d_no_pr, "implementing").contains(&ws[0].id)
        && !column(&d_no_pr, "merged").contains(&ws[0].id);
    let closed_pr_not_merged = !column(&d_no_pr, "merged").contains(&ws[2].id);
    let stale_merged_stayed_review = column(&d_no_pr, "review").contains(&ws[4].id);

    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![stale_merged_line.clone()])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );

    let ok_pt = center_of(&mut shell, &format!("card-merge-ok:{}", ws[0].id));
    dispatch_pointer(
        &mut shell,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: ok_pt,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: ok_pt,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
        ],
    );
    let mut changed_tok = stale_merged_line;
    changed_tok.groups[0].needs_ok = Some(MergeApproval("tok-2".to_string()));
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![changed_tok])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    release_drag(&mut shell, ok_pt);
    shell.next_frames(4);
    let approval_tok_guarded =
        shell.nav(|n, _, cx| n.services.merge_lines.read(cx).test_actions().is_empty());
    j.guard(
        "waiting question beats Merged, stale/no-PR/closed-PR Merged entries ignored, OK release ignores new approval, and GithubQueue falls back even after navigating away",
        question_beats_merged
            && stale_merged_stayed_review
            && switched_branch_implementing
            && closed_pr_not_merged
            && approval_tok_guarded
            && other_refusal_no_fallback
            && github_queue_fell_back,
        json!({
            "questionBeatsMerged": question_beats_merged,
            "staleMergedInReview": stale_merged_stayed_review,
            "switchedBranchImplementing": switched_branch_implementing,
            "closedPrNotMerged": closed_pr_not_merged,
            "approvalTokGuarded": approval_tok_guarded,
            "otherRefusalNoFallback": other_refusal_no_fallback,
            "githubQueueFellBack": github_queue_fell_back,
        }),
    );

    j.step("with merge_line off, the board, menu, and sidebar filter stay unchanged");
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: false,
            ..TestMergeState::default()
        }),
    );
    let off_dump = shell.dump();
    shell.right_click(&format!("card:{}", ws[3].id));
    let (_, menu_off) = shell.wait(SETTLE, |d| painted(d, "menu:change-pr"));
    shell.key("escape");
    shell.click("projects-filter");
    let (_, filter_off) = shell.wait(SETTLE, |d| painted(d, "menu:filter:working"));
    shell.key("escape");
    j.guard(
        "feature off hides merge menu items and MERGE filter",
        off_dump["shell"]["board"]["mergeLine"]["enabled"] == false
            && !painted(&menu_off, "menu:merge-join")
            && !painted(&menu_off, "menu:merge-next")
            && !painted(&filter_off, "menu:filter:merge"),
        json!({
            "enabled": off_dump["shell"]["board"]["mergeLine"]["enabled"],
            "hasJoin": painted(&menu_off, "menu:merge-join"),
            "hasFilter": painted(&filter_off, "menu:filter:merge"),
        }),
    );

    j.step("injected states: Failed with agent fixing, Held, CheckingTarget, WaitsForBase/Conflict, and server refusal rollback");
    let now = now_ms();
    let main_line = sample_main_line(&project, &ws, now);
    let mut previews = HashMap::new();
    previews.insert(
        ws[6].id.clone(),
        MergeJoinPreview {
            target: "main".to_string(),
            method: MergeMethod::Squash,
            places: MergePlaces {
                next: true,
                after: vec![ws[2].id.clone(), ws[3].id.clone(), ws[4].id.clone()],
            },
            refusal: None,
        },
    );
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![main_line])]),
            previews: previews.clone(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let has_fixing_working = painted(&shell.dump(), &format!("sidebar-chip:{}:WORKING", ws[5].id));
    let order_before_refusal = column(&shell.dump(), "review");
    shell.nav(|n, _, cx| {
        n.services.merge_lines.update(cx, |ml, cx| {
            ml.update_test_state(
                |t| {
                    t.refuse_next = Some(UiError {
                        code: "above_base".to_string(),
                        message: "Can't move above its base branch.".to_string(),
                        remedy: None,
                    });
                },
                cx,
            );
        });
    });
    let ws3_pt = center_of(&mut shell, &format!("card:{}", ws[3].id));
    let ws4_b = shell
        .bounds_of(&format!("card:{}", ws[4].id))
        .expect("ws4 bounds");
    let below_ws4 = point(
        ws4_b.origin.x + ws4_b.size.width * 0.5,
        ws4_b.origin.y + ws4_b.size.height - px(6.0),
    );
    begin_drag(&mut shell, ws3_pt, below_ws4);
    release_drag(&mut shell, below_ws4);
    let (refused_toast, _) = shell.wait(SETTLE, |d| {
        !d["shell"]["toast"].is_null() && column(d, "review") == order_before_refusal
    });

    let held_line = sample_unshown_states_line(
        &project,
        &ws,
        MergeLineState::Held {
            hold: MergeHold::RateLimited,
            detail: String::new(),
            retry_at: None,
        },
        now,
    );
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![held_line])]),
            previews: previews.clone(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let d_held = shell.dump();
    let held_keeps_merge_1 = painted(&d_held, &format!("sidebar-chip:{}:MERGE 1", ws[0].id));
    let waits_for_base_chip = painted(&d_held, &format!("sidebar-chip:{}:MERGE 2", ws[1].id));
    shell.click("projects-filter");
    shell.wait(SETTLE, |d| painted(d, "menu:filter:merge"));
    shell.click("menu:filter:merge");
    let (_, d_held_filt) = shell.wait(SETTLE, |d| painted(d, "projects-filter-bar"));
    let waits_in_merge_filter = painted(&d_held_filt, &format!("workstreams:{}", ws[1].id));
    shell.click("projects-filter-clear");
    shell.wait(SETTLE, |d| !painted(d, "projects-filter-bar"));
    let held_rendered = painted(&d_held, &format!("card:{}", ws[0].id))
        && painted(&d_held, &format!("sidebar-chip:{}:FAILED", ws[3].id))
        && held_keeps_merge_1
        && waits_for_base_chip
        && waits_in_merge_filter
        && hyprlayer_desktop::state::merge_line::hold_label(MergeHold::NoRemote)
            == "Held: no matching remote";

    let checking_target_line = sample_unshown_states_line(
        &project,
        &ws,
        MergeLineState::CheckingTarget {
            since: now - 30_000.0,
        },
        now,
    );
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![checking_target_line])]),
            previews,
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let checking_target_rendered = painted(&shell.dump(), &format!("card:{}", ws[0].id));
    let merged_order_line = MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: Vec::new(),
        out: vec![
            entry(
                &ws[1],
                MergeEntryState::Merged {
                    at: now - 11.0 * 60_000.0,
                },
                None,
                false,
                vec![],
                None,
            ),
            entry(
                &ws[3],
                MergeEntryState::Merged {
                    at: now - 8.0 * 60_000.0,
                },
                None,
                false,
                vec![],
                None,
            ),
            entry(
                &ws[4],
                MergeEntryState::Merged {
                    at: now - 12.0 * 60_000.0,
                },
                None,
                false,
                vec![],
                None,
            ),
            entry(
                &ws[5],
                MergeEntryState::Merged {
                    at: now - 2.0 * 60_000.0,
                },
                None,
                false,
                vec![],
                None,
            ),
        ],
    };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![merged_order_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let merged_col = column(&shell.dump(), "merged");
    let merged_four: Vec<String> = merged_col
        .iter()
        .filter(|id| [&ws[5].id, &ws[3].id, &ws[1].id, &ws[4].id].contains(id))
        .cloned()
        .collect();
    let merged_order_ok = merged_four
        == [
            ws[5].id.clone(),
            ws[3].id.clone(),
            ws[1].id.clone(),
            ws[4].id.clone(),
        ];
    let no_badge_on_failed_or_merged = !painted(&d_held, &format!("merge-number:{}:1", ws[3].id))
        && !painted(&shell.dump(), &format!("merge-number:{}:1", ws[3].id));
    j.guard(
        "injected fixing WORKING chip, refused move rollback, Held/WaitsForBase/Conflict, CheckingTarget, and Merged newest-first render cleanly",
        has_fixing_working
            && refused_toast
            && held_rendered
            && checking_target_rendered
            && merged_order_ok
            && no_badge_on_failed_or_merged,
        json!({
            "fixingWorking": has_fixing_working,
            "refusedToast": refused_toast,
            "heldRendered": held_rendered,
            "checkingTargetRendered": checking_target_rendered,
            "mergedOrderOk": merged_order_ok,
            "noBadgeOnFailedOrMerged": no_badge_on_failed_or_merged,
        }),
    );

    j.step("item 12: failure card trigger, output/conflict/target-fails popovers, narrow window fit, and github_checks_pending");
    let now12 = now_ms();
    let long_output = (1..=40)
        .map(|i| {
            if i == 37 {
                "request: POST https://payments.storefront.test/v1/charges?cart=8f41c2&idempotency_key=retry-3-8f41c2-a7d0-4e19-bb52-6f0c1d9e7a34&currency=usd timed out after 5000ms".to_string()
            } else {
                format!("line {i:02}: test retries_twice_then_gives_up ... FAILED")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut fail_line = sample_main_line(&project, &ws, now12);
    fail_line.in_line[2].github_checks_pending = true;
    fail_line.out = vec![entry(
        &ws[5],
        MergeEntryState::Failed {
            check: "cargo test".to_string(),
            output_tail: long_output.clone(),
            since: now12 - 2.0 * 60_000.0,
        },
        None,
        false,
        vec![],
        None,
    )];
    let foot_pending = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(&[fail_line.clone()], &ws[2].id)
            .expect("ws2 entry"),
        now12,
    );
    let foot_quiet = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(&[fail_line.clone()], &ws[3].id)
            .expect("ws3 entry"),
        now12,
    );
    let foot_failed = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(&[fail_line.clone()], &ws[5].id)
            .expect("ws5 entry"),
        now12,
    );
    let pending_label_ok = foot_pending.text == "GitHub checks" && foot_quiet.text.is_empty();
    let failed_card_ok = foot_failed.text == "Check failed"
        && foot_failed.detail_trigger
        && foot_failed.right == hyprlayer_desktop::state::merge_line::MergeCardRight::Pr(ws[5].pr);

    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![fail_line.clone()])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let detail_trigger = format!("card-merge-detail:{}", ws[5].id);
    shell.wait(SETTLE, |d| painted(d, &detail_trigger));
    shell.click(&detail_trigger);
    let (failed_panel_opened, _) = shell.wait(SETTLE, |d| {
        painted(d, "merge-detail") && d["shell"]["board"]["mergeLine"]["detailPopover"].is_object()
    });
    shell.next_frames(3);
    let d_fail_open = shell.dump();
    let failed_stayed_board = page(&d_fail_open) == "board"
        && d_fail_open["shell"]["board"]["mergeLine"]["dragging"].is_null();
    let fail_pop = &d_fail_open["shell"]["board"]["mergeLine"]["detailPopover"];
    let failed_panel_fields = fail_pop["title"] == json!(ws[5].title)
        && fail_pop["stateLabel"]
            .as_str()
            .is_some_and(|s| s.starts_with("Check failed"))
        && fail_pop["hasResume"] == json!(false)
        && fail_pop["body"]["kind"] == json!("output")
        && fail_pop["body"]["text"] == json!(long_output);
    let failed_scrolled_bottom = fail_pop["maxScrollY"].as_f64().unwrap_or(0.0) > 10.0
        && fail_pop["scrollY"].as_f64().unwrap_or(0.0) < -5.0;
    let panel_bounds_ok = shell.bounds_of("merge-detail").is_some_and(|b| {
        f32::from(b.origin.x) >= 0.0
            && f32::from(b.origin.y) >= 0.0
            && f32::from(b.right()) <= 1440.0
            && f32::from(b.bottom()) <= 900.0
    });
    let last_copy = |d: &Value| {
        d["effects"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|e| e["op"] == "copy")
            .and_then(|e| e["text"].as_str())
            .map(str::to_string)
    };
    shell.click("merge-detail-copy");
    shell.next_frames(2);
    let copy_output_ok = last_copy(&shell.dump()).as_deref() == Some(long_output.as_str());
    shell.click("merge-detail-close");
    let (closed_by_button, _) = shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

    shell.click(&detail_trigger);
    shell.wait(SETTLE, |d| painted(d, "merge-detail"));
    shell.key(if cfg!(target_os = "macos") {
        "cmd-p"
    } else {
        "ctrl-p"
    });
    let (search_over_detail_opened, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_object());
    shell.key("escape");
    let (search_closed_first, _) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"].is_null() && !painted(d, "merge-detail")
    });
    let search_esc_closes_topmost = search_over_detail_opened && search_closed_first;

    shell.click(&detail_trigger);
    shell.wait(SETTLE, |d| painted(d, "merge-detail"));
    shell.key("escape");
    let (closed_by_escape, _) = shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

    shell.click(&detail_trigger);
    shell.wait(SETTLE, |d| painted(d, "merge-detail"));
    dispatch_pointer(
        &mut shell,
        [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(340.0), px(120.0)),
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(340.0), px(120.0)),
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(px(340.0), px(120.0)),
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        ],
    );
    let (closed_by_outside, _) = shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

    let mut empty_fail_line = fail_line.clone();
    empty_fail_line.out[0].state = MergeEntryState::Failed {
        check: "cargo test".to_string(),
        output_tail: String::new(),
        since: now12 - 30_000.0,
    };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![empty_fail_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.click(&detail_trigger);
    let (empty_output_opened, _) = shell.wait(SETTLE, |d| painted(d, "merge-detail"));
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

    let held_card = format!("card:{}", ws[3].id);
    let mut held = |block: MergeBlock, detail: &str| {
        let mut line = sample_main_line(&project, &ws, now12);
        line.in_line[3].state = MergeEntryState::Blocked {
            block,
            detail: detail.to_string(),
            since: now12,
        };
        let foot = hyprlayer_desktop::state::merge_line::merge_foot(
            hyprlayer_desktop::state::merge_line::find_entry(&[line.clone()], &ws[3].id)
                .expect("the held entry"),
            now12,
        );
        seed_merge_state(
            &mut shell,
            Some(TestMergeState {
                enabled: true,
                lines: HashMap::from([(project.clone(), vec![line])]),
                previews: HashMap::new(),
                methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
                refuse_next: None,
                actions: Vec::new(),
            }),
        );
        shell.next_frames(3);
        let height = shell
            .bounds_of(&held_card)
            .map(|b| f32::from(b.size.height));
        let card = shell.bounds_of(&held_card);
        let count = shell.bounds_of(&format!("card-merge-more:{}", ws[3].id));
        let whole = card.zip(count).map(|(card, count)| {
            f32::from(count.size.width) > 8.0 && count.right() <= card.right() - px(40.0)
        });
        (foot.text, height, whole)
    };
    let (_, one_line_height, _) = held(MergeBlock::NeedsReview, "");
    let (one_red, _, one_count) = held(MergeBlock::ChecksFailing, "lint");
    let long = "integration tests on every supported platform (ubuntu-latest, stable, release)";
    let (_, long_height, _) = held(MergeBlock::ChecksFailing, long);
    let (three_red, count_height, three_count) =
        held(MergeBlock::ChecksFailing, &format!("{long}\nlint\nunit"));
    let held_card_ok = one_red == "Checks failing: lint"
        && three_red == format!("Checks failing: {long}")
        && one_count.is_none()
        && three_count == Some(true)
        && one_line_height.is_some()
        && one_line_height == long_height
        && one_line_height == count_height;
    j.guard(
        "a held card names its failing check, counts the others and stays as tall with a long name",
        held_card_ok,
        json!({ "one": one_red, "three": three_red, "count": three_count,
            "sameHeight": one_line_height == long_height && one_line_height == count_height }),
    );

    let conflict_files = vec![
        "src/checkout/session.ts".to_string(),
        "src/checkout/address-form.tsx".to_string(),
        "tests/checkout/session.test.ts".to_string(),
    ];
    let mut conflict_line = sample_main_line(&project, &ws, now12);
    conflict_line.out = vec![entry(
        &ws[5],
        MergeEntryState::Conflict {
            with: Some(MergeParty {
                pr_number: ws[1].pr,
                workstream_id: Some(ws[1].id.clone()),
                title: ws[1].title.clone(),
            }),
            files: conflict_files.clone(),
            since: now12 - 2.0 * 60_000.0,
        },
        None,
        false,
        vec![],
        None,
    )];
    let foot_conflict_3 = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(&[conflict_line.clone()], &ws[5].id)
            .expect("conflict 3 entry"),
        now12,
    );
    let mut conflict_one_line = conflict_line.clone();
    conflict_one_line.out[0].state = MergeEntryState::Conflict {
        with: None,
        files: vec!["src/checkout/session.ts".to_string()],
        since: now12 - 2.0 * 60_000.0,
    };
    let foot_conflict_1 = hyprlayer_desktop::state::merge_line::merge_foot(
        hyprlayer_desktop::state::merge_line::find_entry(&[conflict_one_line], &ws[5].id)
            .expect("conflict 1 entry"),
        now12,
    );
    let conflict_card_ok = foot_conflict_3.text == "Conflict: 3 files"
        && foot_conflict_3.detail_trigger
        && foot_conflict_3.right
            == hyprlayer_desktop::state::merge_line::MergeCardRight::Pr(ws[5].pr)
        && foot_conflict_1.text == "Conflict: 1 file";
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![conflict_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.click(&detail_trigger);
    let (conflict_panel_opened, d_conf_open) = shell.wait(SETTLE, |d| painted(d, "merge-detail"));
    let conf_pop = &d_conf_open["shell"]["board"]["mergeLine"]["detailPopover"];
    let conflict_panel_ok = conflict_panel_opened
        && conf_pop["stateLabel"] == json!(format!("Conflicts with {}", ws[1].title))
        && conf_pop["body"]["kind"] == json!("files")
        && conf_pop["body"]["files"] == json!(conflict_files);
    shell.click("merge-detail-copy");
    shell.next_frames(2);
    let copy_files_ok =
        last_copy(&shell.dump()).as_deref() == Some(conflict_files.join("\n").as_str());
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

    let mut target_fails_line = sample_main_line(&project, &ws, now12);
    target_fails_line.state = MergeLineState::Stopped {
        stop: MergeStop::TargetFails,
        detail: "Running tests/checkout.rs\ntest retries_twice_then_gives_up ... FAILED"
            .to_string(),
        since: now12 - 2.0 * 60_000.0,
        approval: None,
    };
    target_fails_line.in_line[0].state = MergeEntryState::Waiting { place: 1 };
    target_fails_line.in_line[1].state = MergeEntryState::Waiting { place: 2 };
    target_fails_line.in_line[2].github_checks_pending = true;
    target_fails_line.groups.clear();
    target_fails_line.out.clear();
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![target_fails_line.clone()])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let d_target = shell.dump();
    let target_no_card_resume = !painted(&d_target, &format!("card-merge-resume:{}", ws[0].id))
        && painted(&d_target, &format!("card-merge-detail:{}", ws[0].id));
    shell.right_click(&format!("card:{}", ws[0].id));
    let (target_menu_has_resume, _) = shell.wait(SETTLE, |d| painted(d, "menu:merge-resume"));
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "menu:merge-resume"));

    shell.resize(1180.0, 620.0);
    shell.next_frames(4);
    shell.click(&format!("card-merge-detail:{}", ws[0].id));
    let (target_panel_opened, d_target_pop) = shell.wait(SETTLE, |d| {
        painted(d, "merge-detail") && painted(d, "merge-detail-resume")
    });
    let target_pop = &d_target_pop["shell"]["board"]["mergeLine"]["detailPopover"];
    let target_panel_fields = target_panel_opened
        && target_pop["title"] == json!("main")
        && target_pop["hasResume"] == json!(true);
    let narrow_bounds_ok = shell.bounds_of("merge-detail").is_some_and(|b| {
        f32::from(b.origin.x) >= 0.0
            && f32::from(b.origin.y) >= 0.0
            && f32::from(b.right()) <= 1180.0
            && f32::from(b.bottom()) <= 620.0
    });
    shell.click("merge-detail-resume");
    let (target_resumed_and_closed, _) = shell.wait(SETTLE, |d| !painted(d, "merge-detail"));
    let target_resume_action = shell.nav(|n, _, cx| {
        n.services
            .merge_lines
            .read(cx)
            .test_actions()
            .iter()
            .any(|a| a["op"] == "resume" && a["payload"]["target"] == "main")
    });
    shell.resize(1440.0, 900.0);
    shell.next_frames(3);

    let mut other_stop_line = target_fails_line;
    other_stop_line.state = MergeLineState::Stopped {
        stop: MergeStop::TargetChanged,
        detail: String::new(),
        since: now12 - 60_000.0,
        approval: None,
    };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![other_stop_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let d_other_stop = shell.dump();
    let other_stop_keeps_card_resume =
        painted(&d_other_stop, &format!("card-merge-resume:{}", ws[0].id))
            && !painted(&d_other_stop, &format!("card-merge-detail:{}", ws[0].id));

    seed_merge_state(&mut shell, None);
    open_pr(&gh.state, "order-history", not_yet_pr(417, "main"));
    open_pr(
        &gh.state,
        "search-filters",
        FakePr {
            base: "main",
            merge_state: "BLOCKED",
            checks: Vec::new(),
            ..FakePr::new(409, "OPEN")
        },
    );
    let _ = io
        .handle()
        .block_on(client.join_merge_line(ws[3].id.clone(), MergePlace::Back, None));
    let _ = io
        .handle()
        .block_on(client.join_merge_line(ws[4].id.clone(), MergePlace::Back, None));
    let live_lines = io
        .handle()
        .block_on(client.list_merge_lines(project.clone()))
        .expect("list_merge_lines for github_checks_pending");
    let live_pending_true = live_lines
        .iter()
        .flat_map(|l| &l.in_line)
        .find(|e| e.workstream_id == ws[3].id)
        .is_some_and(|e| e.github_checks_pending);
    let live_other_reason_false = live_lines
        .iter()
        .flat_map(|l| &l.in_line)
        .find(|e| e.workstream_id == ws[4].id)
        .is_some_and(|e| !e.github_checks_pending);
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[3].id.clone()));
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[4].id.clone()));

    j.guard(
        "item 12: failure card triggers, output/conflict/target-fails popovers, scroll-to-bottom, copy, narrow bounds, resume placement, and pending github checks",
        pending_label_ok
            && failed_card_ok
            && failed_panel_opened
            && failed_stayed_board
            && failed_panel_fields
            && failed_scrolled_bottom
            && panel_bounds_ok
            && copy_output_ok
            && closed_by_button
            && search_esc_closes_topmost
            && closed_by_escape
            && closed_by_outside
            && empty_output_opened
            && conflict_card_ok
            && conflict_panel_ok
            && copy_files_ok
            && target_no_card_resume
            && target_menu_has_resume
            && target_panel_fields
            && narrow_bounds_ok
            && target_resumed_and_closed
            && target_resume_action
            && other_stop_keeps_card_resume
            && live_pending_true
            && live_other_reason_false,
        json!({
            "pendingLabelOk": pending_label_ok,
            "failedCardOk": failed_card_ok,
            "failedPanelOpened": failed_panel_opened,
            "failedStayedBoard": failed_stayed_board,
            "failedPanelFields": failed_panel_fields,
            "failedScrolledBottom": failed_scrolled_bottom,
            "panelBoundsOk": panel_bounds_ok,
            "copyOutputOk": copy_output_ok,
            "closedByButton": closed_by_button,
            "searchEscClosesTopmost": search_esc_closes_topmost,
            "closedByEscape": closed_by_escape,
            "closedByOutside": closed_by_outside,
            "emptyOutputOpened": empty_output_opened,
            "conflictCardOk": conflict_card_ok,
            "conflictPanelOk": conflict_panel_ok,
            "copyFilesOk": copy_files_ok,
            "targetNoCardResume": target_no_card_resume,
            "targetMenuHasResume": target_menu_has_resume,
            "targetPanelFields": target_panel_fields,
            "narrowBoundsOk": narrow_bounds_ok,
            "targetResumedAndClosed": target_resumed_and_closed,
            "targetResumeAction": target_resume_action,
            "otherStopKeepsCardResume": other_stop_keeps_card_resume,
            "livePendingTrue": live_pending_true,
            "liveOtherReasonFalse": live_other_reason_false,
        }),
    );

    j.step("round 2 item 1: mid-drag board updates recompute slots, keep drop equal to gap, and cancel if held card locks");
    let now_r2 = now_ms();
    open_pr(&gh.state, "guest-checkout", ready_pr(420, "main"));
    io.handle()
        .block_on(client.attach_workstream_pr(ws[2].id.clone(), 420))
        .expect("re-attach ws2 pr for item 1");
    shell.wait(SETTLE, |d| {
        let rev = column(d, "review");
        rev.contains(&ws[2].id)
            && rev.contains(&ws[3].id)
            && rev.contains(&ws[4].id)
            && rev.contains(&ws[5].id)
    });
    let mid_drag_before = MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: vec![MergeGroup {
            id: "g-mid".to_string(),
            workstream_ids: vec![ws[2].id.clone()],
            needs_ok: None,
        }],
        in_line: vec![
            entry(
                &ws[2],
                MergeEntryState::Checking {
                    since: now_r2 - 30_000.0,
                },
                Some("g-mid"),
                false,
                vec![],
                None,
            ),
            entry(
                &ws[3],
                MergeEntryState::Waiting { place: 2 },
                None,
                true,
                vec![ws[4].id.as_str(), ws[5].id.as_str()],
                None,
            ),
            entry(
                &ws[4],
                MergeEntryState::Waiting { place: 3 },
                None,
                true,
                vec![ws[3].id.as_str(), ws[5].id.as_str()],
                None,
            ),
            entry(
                &ws[5],
                MergeEntryState::Waiting { place: 4 },
                None,
                true,
                vec![ws[3].id.as_str(), ws[4].id.as_str()],
                None,
            ),
        ],
        out: Vec::new(),
    };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![mid_drag_before])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let from_ws5 = center_of(&mut shell, &format!("card:{}", ws[5].id));
    let b_ws3_before = shell
        .bounds_of(&format!("card:{}", ws[3].id))
        .expect("ws3 bounds before update");
    let over_ws3_top = point(
        b_ws3_before.origin.x + b_ws3_before.size.width * 0.5,
        b_ws3_before.origin.y + px(8.0),
    );
    begin_drag(&mut shell, from_ws5, over_ws3_top);
    let (mid_drag_started, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["dragging"] == json!(ws[5].id)
            && d["shell"]["board"]["mergeLine"]["hoveredSlot"] == json!(1)
            && painted(d, "merge-drag-gap")
    });
    let mid_drag_after_merge = MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: vec![
            entry(
                &ws[3],
                MergeEntryState::Waiting { place: 1 },
                None,
                true,
                vec![ws[4].id.as_str(), ws[5].id.as_str()],
                None,
            ),
            entry(
                &ws[4],
                MergeEntryState::Waiting { place: 2 },
                None,
                true,
                vec![ws[3].id.as_str(), ws[5].id.as_str()],
                None,
            ),
            entry(
                &ws[5],
                MergeEntryState::Waiting { place: 3 },
                None,
                true,
                vec![ws[3].id.as_str(), ws[4].id.as_str()],
                None,
            ),
        ],
        out: vec![entry(
            &ws[2],
            MergeEntryState::Merged { at: now_r2 },
            None,
            false,
            vec![],
            None,
        )],
    };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![mid_drag_after_merge.clone()])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.next_frames(4);
    let b_ws3_after = shell
        .bounds_of(&format!("card:{}", ws[3].id))
        .expect("ws3 bounds after update");
    let after_ws3_pos = point(
        b_ws3_after.origin.x + b_ws3_after.size.width * 0.5,
        b_ws3_after.bottom() + px(4.0),
    );
    dispatch_pointer(
        &mut shell,
        [PlatformInput::MouseMove(MouseMoveEvent {
            position: after_ws3_pos,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })],
    );
    let (mid_recomputed_slot, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["dragging"] == json!(ws[5].id)
            && d["shell"]["board"]["mergeLine"]["hoveredSlot"] == json!(1)
            && painted(d, "merge-drag-gap")
    });
    release_drag(&mut shell, after_ws3_pos);
    shell.next_frames(3);
    let mid_drop_matches_gap = shell.nav(|n, _, cx| {
        n.services
            .merge_lines
            .read(cx)
            .test_actions()
            .iter()
            .any(|a| {
                a["op"] == "move"
                    && a["payload"]["workstreamId"] == ws[5].id
                    && a["payload"]["place"] == json!({ "kind": "after", "workstreamId": ws[3].id })
            })
    });
    let from_ws4 = center_of(&mut shell, &format!("card:{}", ws[4].id));
    let over_ws3_lock = center_of(&mut shell, &format!("card:{}", ws[3].id));
    begin_drag(&mut shell, from_ws4, over_ws3_lock);
    let (lock_drag_started, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["dragging"] == json!(ws[4].id)
    });
    let mut locked_line = mid_drag_after_merge;
    locked_line.in_line[1].state = MergeEntryState::Checking { since: now_r2 };
    locked_line.in_line[1].places = MergePlaces::default();
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![locked_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let (lock_drag_cancelled, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["dragging"].is_null() && !painted(d, "merge-drag-gap")
    });
    release_drag(&mut shell, over_ws3_lock);
    j.guard(
        "mid-drag board changes recompute drop slots so drop matches gap and cancel if held card locks",
        mid_drag_started
            && mid_recomputed_slot
            && mid_drop_matches_gap
            && lock_drag_started
            && lock_drag_cancelled,
        json!({
            "started": mid_drag_started,
            "recomputed": mid_recomputed_slot,
            "dropMatchesGap": mid_drop_matches_gap,
            "lockStarted": lock_drag_started,
            "lockCancelled": lock_drag_cancelled,
        }),
    );

    j.step("round 2 items 2 and 3: Changes panel queues pending checks with quiet GitHub checks and hides Merge tooltip while menu is open");
    seed_merge_state(&mut shell, None);
    open_pr(&gh.state, "order-history", not_yet_pr(417, "main"));
    io.handle()
        .block_on(client.attach_workstream_pr(ws[3].id.clone(), 417))
        .expect("attach pending pr for item 2/3");
    shell.click(&format!("workstreams:{}", ws[3].id));
    let (pending_panel_can_merge, d_pending_panel) = shell.wait(SETTLE, |d| {
        let bar = &d["shell"]["changes"]["pr"];
        bar["number"] == json!(417)
            && bar["merge"]["can"] == json!(true)
            && painted(d, "changes-pr-merge")
            && painted(d, "changes-pr-github-checks")
            && !painted(d, "changes-pr-merge-reason")
    });
    let closed_tips = shell.hover_tips("changes-pr-merge");
    let tip_shown_closed = closed_tips
        .iter()
        .any(|t| t.contains("Put in the merge queue"));
    shell.click("changes-pr-merge");
    let (menu_opened, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
    let open_tips = shell.hover_tips("changes-pr-merge");
    let no_tip_while_open =
        open_tips.is_empty() && painted(&shell.dump(), "changes-pr-merge:squash");
    shell.click("changes-pr-merge:squash");
    let (queued_keeps_checks, _) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["merge"]["inLine"] == json!("Queue 1")
            && painted(d, "changes-pr-github-checks")
    });
    shell.click("changes-pr-merge");
    shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:take-out"));
    shell.click("changes-pr-merge:take-out");
    shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["merge"]["inLine"].is_null()
    });
    let proj_back_r2 = project.clone();
    shell.nav(move |n, _, cx| {
        n.changes = None;
        n.go(Route::project(&proj_back_r2), cx);
    });
    shell.wait(SETTLE, |d| painted(d, &card0));
    j.guard(
        "pending checks can join from Changes panel with quiet GitHub checks and no tooltip over open menu",
        pending_panel_can_merge
            && tip_shown_closed
            && menu_opened
            && no_tip_while_open
            && queued_keeps_checks,
        json!({
            "canMerge": pending_panel_can_merge,
            "tipClosed": tip_shown_closed,
            "closedTips": closed_tips,
            "openTips": open_tips,
            "menuOpened": menu_opened,
            "noTipOpen": no_tip_while_open,
            "queuedKeepsChecks": queued_keeps_checks,
            "reason": d_pending_panel["shell"]["changes"]["pr"]["merge"]["reason"],
        }),
    );

    j.step("round 2 item 4: Triage and Table show NeedsOk and stopped-queue first card under Needs you");
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(
                project.clone(),
                vec![sample_needs_ok_line(&project, &ws, now_r2)],
            )]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.click("board-view-triage");
    let (triage_needs_ok, d_triage_ok) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["view"] == json!("triage")
            && d["shell"]["board"]["triage"]["needs_you"]
                .as_array()
                .is_some_and(|a| a.contains(&json!(ws[0].id)) && a.contains(&json!(ws[1].id)))
    });
    shell.click("board-view-table");
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["view"] == json!("table") && painted(d, "table-rows-workstreams")
    });
    shell.click("table-rows-workstreams");
    let (table_needs_ok, d_table_ok) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["view"] == json!("table")
            && d["shell"]["board"]["table"][&ws[0].id]["state"] == json!("Needs you")
            && d["shell"]["board"]["table"][&ws[0].id]["now"] == json!("Needs your OK")
    });
    let mut stopped_triage_line = sample_main_line(&project, &ws, now_r2);
    stopped_triage_line.state = MergeLineState::Stopped {
        stop: MergeStop::TargetFails,
        detail: "test failed".to_string(),
        since: now_r2 - 60_000.0,
        approval: None,
    };
    stopped_triage_line.groups.clear();
    stopped_triage_line.in_line[0].state = MergeEntryState::Waiting { place: 1 };
    stopped_triage_line.in_line[1].state = MergeEntryState::Waiting { place: 2 };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![stopped_triage_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let (table_stopped, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["table"][&ws[0].id]["state"] == json!("Needs you")
            && d["shell"]["board"]["table"][&ws[0].id]["now"] == json!("main fails its check")
            && d["shell"]["board"]["table"][&ws[1].id]["state"] == json!("Idle")
    });
    shell.click("board-view-triage");
    let (triage_stopped, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["triage"]["needs_you"]
            .as_array()
            .is_some_and(|a| a.contains(&json!(ws[0].id)) && !a.contains(&json!(ws[1].id)))
    });
    shell.click("board-view-board");
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["view"] == json!("board") && painted(d, &card0)
    });
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.set_active(false);
    hyprlayer_desktop::notify::click(Target {
        workstream_id: ws[0].id.clone(),
        about: About::MergeQueue {
            project_path: project.clone(),
        },
        ask: None,
        server_id: None,
        project_path: None,
    });
    let (queue_shown, d_queue) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["project"] == json!(project) && painted(d, &card0)
    });
    shell.next_frames(3);
    let window = shell.bounds();
    let in_view = (shell.bounds_of(&card0))
        .is_some_and(|b| b.top() >= gpui::px(0.) && b.bottom() <= window.size.height);
    j.guard(
        "a click on the queue's notification brings the window forward on the board at that item",
        queue_shown && in_view && shell.is_active(),
        json!({ "shown": queue_shown, "inView": in_view, "view": d_queue["shell"]["board"]["view"] }),
    );
    j.guard(
        "NeedsOk and stopped-queue first card appear under Needs you in Triage and Table",
        triage_needs_ok && table_needs_ok && table_stopped && triage_stopped,
        json!({
            "triageNeedsOk": triage_needs_ok,
            "tableNeedsOk": table_needs_ok,
            "tableStopped": table_stopped,
            "triageStopped": triage_stopped,
            "triageIdleHasWs0": d_triage_ok["shell"]["board"]["triage"]["idle"]
                .as_array()
                .is_some_and(|a| a.contains(&json!(ws[0].id))),
            "tableWs0State": d_table_ok["shell"]["board"]["table"][&ws[0].id]["state"],
        }),
    );

    j.step("round 2 items 7 and 9: stacked conflict panel instructs merging target and draft PR shows disabled Merge");
    let mut stack_conf_line = sample_main_line(&project, &ws, now_r2);
    stack_conf_line.groups.clear();
    stack_conf_line.in_line = vec![entry(
        &ws[3],
        MergeEntryState::Conflict {
            with: Some(MergeParty {
                pr_number: ws[2].pr,
                workstream_id: Some(ws[2].id.clone()),
                title: ws[2].title.clone(),
            }),
            files: vec!["src/checkout/session.ts".to_string()],
            since: now_r2 - 60_000.0,
        },
        None,
        false,
        vec![],
        None,
    )];
    stack_conf_line.out.clear();
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![stack_conf_line])]),
            previews: HashMap::from([(
                ws[5].id.clone(),
                MergeJoinPreview {
                    target: "main".to_string(),
                    method: MergeMethod::Squash,
                    places: MergePlaces::default(),
                    refusal: Some(MergeRefusal::Draft),
                },
            )]),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.click(&format!("card-merge-detail:{}", ws[3].id));
    let (stack_conf_opened, d_stack_conf) = shell.wait(SETTLE, |d| {
        painted(d, "merge-detail") && painted(d, "merge-detail-hint")
    });
    let stack_pop = &d_stack_conf["shell"]["board"]["mergeLine"]["detailPopover"];
    let stack_hint_ok = stack_pop["stateLabel"] == json!("Conflicts with main")
        && stack_pop["hint"] == json!("Merge main into this branch and resolve each conflict.");
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "merge-detail"));
    let mut release_conf_line = sample_main_line(&project, &ws, now_r2);
    release_conf_line.target = "release".to_string();
    release_conf_line.in_line = vec![entry(
        &ws[3],
        MergeEntryState::Conflict {
            with: Some(MergeParty {
                pr_number: 415,
                workstream_id: Some(ws[1].id.clone()),
                title: ws[1].title.clone(),
            }),
            files: vec!["src/price.rs".to_string()],
            since: now_r2 - 30_000.0,
        },
        None,
        false,
        vec![],
        None,
    )];
    release_conf_line.out.clear();
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![release_conf_line])]),
            previews: HashMap::from([(
                ws[5].id.clone(),
                MergeJoinPreview {
                    target: "release".to_string(),
                    method: MergeMethod::Squash,
                    places: MergePlaces::default(),
                    refusal: Some(MergeRefusal::Draft),
                },
            )]),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.click(&format!("card-merge-detail:{}", ws[3].id));
    let (release_conf_opened, d_release_conf) = shell.wait(SETTLE, |d| {
        painted(d, "merge-detail") && painted(d, "merge-detail-hint")
    });
    let release_pop = &d_release_conf["shell"]["board"]["mergeLine"]["detailPopover"];
    let release_hint_ok = release_conf_opened
        && release_pop["stateLabel"] == json!("Conflicts with release")
        && release_pop["hint"]
            == json!("Merge release into this branch and resolve each conflict.");
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "merge-detail"));
    shell.right_click(&format!("card:{}", ws[5].id));
    let (draft_disabled_ok, d_draft_menu) = shell.wait(SETTLE, |d| {
        painted(d, "menu:merge-join-disabled") && painted(d, "menu:merge-join-disabled:hint")
    });
    let draft_no_join = !painted(&d_draft_menu, "menu:merge-join");
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "menu:merge-join-disabled"));
    j.guard(
        "stacked conflict detail panel guides merging target and draft menu shows disabled Merge",
        stack_conf_opened && stack_hint_ok && release_hint_ok && draft_disabled_ok && draft_no_join,
        json!({
            "stackConfOpened": stack_conf_opened,
            "stackHintOk": stack_hint_ok,
            "releaseHintOk": release_hint_ok,
            "draftDisabledOk": draft_disabled_ok,
            "draftNoJoin": draft_no_join,
        }),
    );

    j.step("round 2 item 10: disconnecting preserves queue state and hides actions");
    seed_merge_state(&mut shell, None);
    open_pr(&gh.state, "order-history", ready_pr(417, "main"));
    open_pr(&gh.state, "search-filters", not_yet_pr(409, "main"));
    io.handle()
        .block_on(client.attach_workstream_pr(ws[3].id.clone(), 417))
        .expect("attach ws3 ready pr for item 10");
    io.handle()
        .block_on(client.attach_workstream_pr(ws[4].id.clone(), 409))
        .expect("attach ws4 pending pr for item 10");
    io.handle()
        .block_on(client.join_merge_line(ws[3].id.clone(), MergePlace::Back, None))
        .expect("join ws3 for item 10");
    io.handle()
        .block_on(client.join_merge_line(ws[4].id.clone(), MergePlace::Back, None))
        .expect("join ws4 for item 10");
    let (live_ready_before_cut, _) = shell.wait(Duration::from_secs(45), |d| {
        d["shell"]["board"]["mergeLine"]["connected"] == json!(true)
            && painted(d, &format!("card-merge-ok:{}", ws[3].id))
            && d["shell"]["board"]["mergeLine"]["inLine"]
                .as_array()
                .is_some_and(|a| a.contains(&json!(ws[3].id)) && a.contains(&json!(ws[4].id)))
    });
    shell.link().cut(true);
    let (disconnected_kept_state, d_disc) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["connected"] == json!(false)
            && d["shell"]["board"]["mergeLine"]["enabled"] == json!(true)
    });
    let disc_keeps_queue = d_disc["shell"]["board"]["mergeLine"]["inLine"]
        .as_array()
        .is_some_and(|a| a.contains(&json!(ws[3].id)) && a.contains(&json!(ws[4].id)))
        && painted(&d_disc, &format!("merge-number:{}:1", ws[3].id))
        && !painted(&d_disc, &format!("card-merge-ok:{}", ws[3].id));
    shell.right_click(&format!("card:{}", ws[4].id));
    shell.next_frames(3);
    let d_disc_menu = shell.dump();
    let disc_no_menu_actions = !painted(&d_disc_menu, "menu:merge-take-out")
        && !painted(&d_disc_menu, "menu:merge-next")
        && !painted(&d_disc_menu, "menu:merge-join");
    shell.key("escape");
    shell.next_frames(2);
    let from_disc = center_of(&mut shell, &format!("card:{}", ws[4].id));
    let drop_away = point(from_disc.x, from_disc.y - px(140.0));
    begin_drag(&mut shell, from_disc, drop_away);
    shell.next_frames(2);
    let disc_no_drag = shell.dump()["shell"]["board"]["mergeLine"]["dragging"].is_null();
    release_drag(&mut shell, drop_away);
    shell.link().cut(false);
    let (reconnected_ok, _) = shell.wait(Duration::from_secs(45), |d| {
        d["shell"]["board"]["mergeLine"]["connected"] == json!(true)
            && painted(d, &format!("card-merge-ok:{}", ws[3].id))
    });
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[3].id.clone()));
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(ws[4].id.clone()));
    j.guard(
        "disconnect keeps last-known queue cards and numbers with no actions, and reconnect restores actions",
        live_ready_before_cut
            && disconnected_kept_state
            && disc_keeps_queue
            && disc_no_menu_actions
            && disc_no_drag
            && reconnected_ok,
        json!({
            "readyBeforeCut": live_ready_before_cut,
            "disconnected": disconnected_kept_state,
            "keepsQueue": disc_keeps_queue,
            "noMenuActions": disc_no_menu_actions,
            "noDrag": disc_no_drag,
            "reconnected": reconnected_ok,
        }),
    );

    j.step("round 2 item 11: column clamp on mid-drag card departure never counts as user scroll");
    open_pr(&gh.state, "gift-cards", ready_pr(418, "main"));
    io.handle()
        .block_on(client.attach_workstream_pr(ws[6].id.clone(), 418))
        .expect("re-attach ws6 pr for item 11");
    shell.wait(SETTLE, |d| {
        let rev = column(d, "review");
        rev.contains(&ws[2].id)
            && rev.contains(&ws[3].id)
            && rev.contains(&ws[4].id)
            && rev.contains(&ws[5].id)
            && rev.contains(&ws[6].id)
    });
    let clamp_line_before = MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: vec![entry(
            &ws[2],
            MergeEntryState::Waiting { place: 1 },
            None,
            true,
            vec![],
            None,
        )],
        out: Vec::new(),
    };
    let bottom_ws = column(&shell.dump(), "review")
        .into_iter()
        .rfind(|id| id != &ws[2].id)
        .expect("bottom unqueued review card");
    let clamp_previews = HashMap::from([(
        bottom_ws.clone(),
        MergeJoinPreview {
            target: "main".to_string(),
            method: MergeMethod::Squash,
            places: MergePlaces {
                next: true,
                after: vec![ws[2].id.clone()],
            },
            refusal: None,
        },
    )]);
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![clamp_line_before])]),
            previews: clamp_previews.clone(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.resize(1440.0, 440.0);
    shell.next_frames(4);
    let rev_center = center_of(&mut shell, "column:review");
    for _ in 0..4 {
        dispatch_pointer(
            &mut shell,
            [PlatformInput::Scroll(ScrollEvent {
                position: rev_center,
                delta: ScrollDelta::Pixels(point(px(0.0), px(-200.0))),
                ..Default::default()
            })],
        );
    }
    let (clamp_scrolled_bottom, d_clamp_scroll) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["reviewScrollY"]
            .as_f64()
            .is_some_and(|y| y < -20.0)
            && painted(d, &format!("card:{bottom_ws}"))
    });
    let scroll_before_clamp = d_clamp_scroll["shell"]["board"]["mergeLine"]["reviewScrollY"]
        .as_f64()
        .unwrap_or(0.0);
    let from_bottom = center_of(&mut shell, &format!("card:{bottom_ws}"));
    let slight_up = point(from_bottom.x, from_bottom.y - px(7.0));
    begin_drag(&mut shell, from_bottom, slight_up);
    let (clamp_drag_active_no_gap, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["dragging"] == json!(bottom_ws)
            && d["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
            && !painted(d, "merge-drag-gap")
    });
    let clamp_line_after = MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: Vec::new(),
        out: vec![entry(
            &ws[2],
            MergeEntryState::Merged { at: now_r2 },
            None,
            false,
            vec![],
            None,
        )],
    };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![clamp_line_after])]),
            previews: clamp_previews,
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let (column_clamped, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["reviewScrollY"]
            .as_f64()
            .is_some_and(|y| y > scroll_before_clamp + 20.0)
    });
    shell.next_frames(3);
    dispatch_pointer(
        &mut shell,
        [PlatformInput::Scroll(ScrollEvent {
            position: rev_center,
            delta: ScrollDelta::Pixels(point(px(0.0), px(-4.0))),
            ..Default::default()
        })],
    );
    shell.next_frames(3);
    let d_after_tick = shell.dump();
    let tick_kept_no_gap = d_after_tick["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null()
        && !painted(&d_after_tick, "merge-drag-gap");
    release_drag(&mut shell, slight_up);
    shell.next_frames(3);
    let clamp_release_no_join =
        shell.nav(|n, _, cx| n.services.merge_lines.read(cx).test_actions().is_empty());
    shell.resize(1440.0, 900.0);
    shell.next_frames(3);
    j.guard(
        "column scroll clamp when a card above leaves mid-drag never counts as user scroll or joins on release",
        clamp_scrolled_bottom
            && clamp_drag_active_no_gap
            && column_clamped
            && tick_kept_no_gap
            && clamp_release_no_join,
        json!({
            "scrolledBottom": clamp_scrolled_bottom,
            "dragActiveNoGap": clamp_drag_active_no_gap,
            "columnClamped": column_clamped,
            "tickKeptNoGap": tick_kept_no_gap,
            "releaseNoJoin": clamp_release_no_join,
        }),
    );

    j.step(
        "round 2 item 12: Escape closes topmost layer first between side drawer and output panel",
    );
    let mut esc_line = sample_main_line(&project, &ws, now_r2);
    esc_line.out = vec![entry(
        &ws[5],
        MergeEntryState::Failed {
            check: "cargo test".to_string(),
            output_tail: "test failed".to_string(),
            since: now_r2 - 60_000.0,
        },
        None,
        false,
        vec![],
        None,
    )];
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![esc_line])]),
            previews: HashMap::new(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    shell.resize(600.0, 900.0);
    let (esc_compact, _) = shell.wait(SETTLE, |d| d["shell"]["compact"] == json!(true));
    let _ = shell.chord("view.toggleProjectSidebar");
    let (drawer_first, _) = shell.wait(SETTLE, |d| d["shell"]["drawer"] == json!("project"));
    let board_entity = shell.nav(|n, _, _| n.board.clone());
    let ws5_for_esc = ws[5].id.clone();
    shell.cx.update_entity(&board_entity, |b, cx| {
        b.toggle_detail_popover(ws5_for_esc.clone(), cx);
    });
    let (detail_over_drawer, _) = shell.wait(SETTLE, |d| {
        painted(d, "merge-detail") && d["shell"]["drawer"] == json!("project")
    });
    shell.nav(|_, window, cx| window.blur(cx));
    shell.key("escape");
    let (esc1_closed_detail_kept_drawer, _) = shell.wait(SETTLE, |d| {
        !painted(d, "merge-detail") && d["shell"]["drawer"] == json!("project")
    });
    shell.key("escape");
    let (esc2_closed_drawer, _) = shell.wait(SETTLE, |d| d["shell"]["drawer"].is_null());

    let ws5_for_esc2 = ws[5].id.clone();
    shell.cx.update_entity(&board_entity, |b, cx| {
        b.toggle_detail_popover(ws5_for_esc2.clone(), cx);
    });
    let (detail_first, _) = shell.wait(SETTLE, |d| painted(d, "merge-detail"));
    let _ = shell.chord("view.toggleProjectSidebar");
    let (drawer_over_detail, _) = shell.wait(SETTLE, |d| {
        d["shell"]["drawer"] == json!("project") && painted(d, "merge-detail")
    });
    shell.key("escape");
    let (esc3_closed_drawer_kept_detail, _) = shell.wait(SETTLE, |d| {
        d["shell"]["drawer"].is_null() && painted(d, "merge-detail")
    });
    shell.key("escape");
    let (esc4_closed_detail, _) = shell.wait(SETTLE, |d| !painted(d, "merge-detail"));
    shell.resize(1440.0, 900.0);
    shell.next_frames(3);
    j.guard(
        "Escape closes output panel before older side drawer when focus is outside board, and drawer before older output panel",
        esc_compact
            && drawer_first
            && detail_over_drawer
            && esc1_closed_detail_kept_drawer
            && esc2_closed_drawer
            && detail_first
            && drawer_over_detail
            && esc3_closed_drawer_kept_detail
            && esc4_closed_detail,
        json!({
            "compact": esc_compact,
            "drawerFirst": drawer_first,
            "detailOverDrawer": detail_over_drawer,
            "esc1ClosedDetailKeptDrawer": esc1_closed_detail_kept_drawer,
            "esc2ClosedDrawer": esc2_closed_drawer,
            "detailFirst": detail_first,
            "drawerOverDetail": drawer_over_detail,
            "esc3ClosedDrawerKeptDetail": esc3_closed_drawer_kept_detail,
            "esc4ClosedDetail": esc4_closed_detail,
        }),
    );

    j.step("round 2 review: switched branch with or without its own PR stays active and unarchived when queued PR merges unfocused with Archive on merge on");
    seed_merge_state(&mut shell, None);
    io.handle().block_on(async {
        let mut s = client.get_app_settings().await.expect("get_app_settings");
        s.git.archive_on_merge = true;
        s.git.automerge = false;
        client.set_app_settings(s).await.expect("set_app_settings");
        for line in client
            .list_merge_lines(project.clone())
            .await
            .unwrap_or_default()
        {
            for e in line.in_line {
                let _ = client.take_out_merge_entry(e.workstream_id).await;
            }
        }
    });
    shell.nav(|n, _, cx| n.services.settings.update(cx, |s, cx| s.refresh(cx)));
    let settings_entity = shell.cx.read(|cx| {
        shell
            .desktop
            .read(cx)
            .navigation
            .read(cx)
            .services
            .settings
            .clone()
    });
    let deadline_set = Instant::now() + SETTLE;
    while Instant::now() < deadline_set {
        if shell.cx.read(|cx| {
            settings_entity
                .read(cx)
                .view()
                .is_some_and(|s| s.git.archive_on_merge)
        }) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        shell.cx.run_until_parked();
    }
    let create_isolated = |j: &mut Journey, title: &str, file: &str| {
        let view = io
            .handle()
            .block_on(j.call(
                &client,
                Request::CreateWorkstream {
                    project_path: project.clone(),
                    title: title.into(),
                    base: None,
                    mode: WorktreeMode::Isolated,
                    branch: None,
                    branch_prefix: None,
                },
            ))
            .expect("create isolated ws");
        let id = text(&view, "/item/id");
        let branch: &'static str = Box::leak(text(&view, "/item/branch").into_boxed_str());
        let wt = PathBuf::from(text(&view, "/item/worktreePath"));
        std::fs::write(wt.join(file), format!("{file}\n")).expect("write branch file");
        sandbox.git(&wt, &["add", file]);
        sandbox.git(&wt, &["commit", "--quiet", "-m", file]);
        sandbox.git(&wt, &["push", "--quiet", "origin", branch]);
        (id, branch, wt)
    };
    let (ws_sw_pr, br_sw_pr, wt_sw_pr) = create_isolated(&mut j, "Switch with PR", "sw_pr.txt");
    let (ws_sw_no, br_sw_no, wt_sw_no) = create_isolated(&mut j, "Switch no PR", "sw_no.txt");
    open_pr(&gh.state, br_sw_pr, ready_pr(430, "main"));
    open_pr(&gh.state, br_sw_no, ready_pr(431, "main"));
    io.handle()
        .block_on(client.join_merge_line(ws_sw_pr.clone(), MergePlace::Back, None))
        .expect("join ws_sw_pr");
    shell.wait(SETTLE, |d| painted(d, &format!("card-merge-ok:{ws_sw_pr}")));

    sandbox.git(&wt_sw_pr, &["checkout", "--quiet", "-b", "second-with-pr"]);
    sandbox.git(&wt_sw_pr, &["push", "--quiet", "origin", "second-with-pr"]);
    open_pr(&gh.state, "second-with-pr", ready_pr(439, "main"));

    shell.click(&format!("workstreams:{ws_sw_pr}"));
    let (sw_pr_shows_439, _) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["number"] == json!(439)
            && d["shell"]["changes"]["pr"]["state"] == json!("open")
    });
    io.handle()
        .block_on(client.set_foreground(false))
        .expect("unfocus for sw_pr");
    let sw_approval_1 = io
        .handle()
        .block_on(client.list_merge_lines(project.clone()))
        .expect("list lines")
        .first()
        .and_then(|l| l.groups.first())
        .and_then(|g| g.needs_ok.clone())
        .expect("approval for sw_pr");
    io.handle()
        .block_on(client.approve_merge_group(project.clone(), "main".to_string(), sw_approval_1))
        .expect("approve sw_pr");
    let (pr430_merged, _) = shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.list_merge_lines(project.clone()))
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .is_some_and(|l| {
                l.out.iter().any(|e| {
                    e.workstream_id == ws_sw_pr && matches!(e.state, MergeEntryState::Merged { .. })
                })
            })
    });
    let (_, d_after_sw_pr) = shell.wait(Duration::from_secs(2), |_| false);
    let sw_pr_still_listed = painted(&d_after_sw_pr, &format!("workstreams:{ws_sw_pr}"));
    let sw_pr_still_439 = d_after_sw_pr["shell"]["changes"]["pr"]["number"] == json!(439)
        && d_after_sw_pr["shell"]["changes"]["pr"]["state"] == json!("open");
    let sw_pr_server_active = io
        .handle()
        .block_on(client.list_workstreams(project.clone(), false))
        .expect("list ws after sw_pr")
        .iter()
        .any(|w| w.item.id == ws_sw_pr);

    io.handle()
        .block_on(client.join_merge_line(ws_sw_no.clone(), MergePlace::Back, None))
        .expect("join ws_sw_no");
    let (sw_no_approval_ready, _) = shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.list_merge_lines(project.clone()))
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .and_then(|l| l.groups.into_iter().next())
            .is_some_and(|g| g.workstream_ids.contains(&ws_sw_no) && g.needs_ok.is_some())
    });
    shell.click(&format!("workstreams:{ws_sw_no}"));
    let (sw_no_opened, _) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && d["shell"]["changes"]["pr"]["number"] == json!(431)
    });
    sandbox.git(&wt_sw_no, &["checkout", "--quiet", "-b", "second-no-pr"]);
    io.handle()
        .block_on(client.set_foreground(false))
        .expect("unfocus for sw_no");
    let sw_approval_2 = io
        .handle()
        .block_on(client.list_merge_lines(project.clone()))
        .expect("list lines sw_no")
        .first()
        .and_then(|l| l.groups.first())
        .and_then(|g| g.needs_ok.clone())
        .expect("approval for sw_no");
    io.handle()
        .block_on(client.approve_merge_group(project.clone(), "main".to_string(), sw_approval_2))
        .expect("approve sw_no");
    let (pr431_merged, _) = shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.list_merge_lines(project.clone()))
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .is_some_and(|l| {
                l.out.iter().any(|e| {
                    e.workstream_id == ws_sw_no && matches!(e.state, MergeEntryState::Merged { .. })
                })
            })
    });
    let (_, d_after_sw_no) = shell.wait(Duration::from_secs(2), |_| false);
    let sw_no_still_listed = painted(&d_after_sw_no, &format!("workstreams:{ws_sw_no}"));
    let sw_no_not_merged_panel =
        d_after_sw_no["shell"]["changes"]["pr"]["state"] != json!("merged");
    let sw_no_server_active = io
        .handle()
        .block_on(client.list_workstreams(project.clone(), false))
        .expect("list ws after sw_no")
        .iter()
        .any(|w| w.item.id == ws_sw_no);
    let sw_no_status_not_merged = !matches!(
        io.handle()
            .block_on(client.workstream_pr_status(ws_sw_no.clone()))
            .expect("pr status sw_no"),
        hyprlayer_core::pr::PrLookup::Found { ref pr }
            if pr.state == hyprlayer_core::pr::PrState::Merged
    );
    io.handle().block_on(async {
        let mut s = client.get_app_settings().await.expect("get_app_settings");
        s.git.archive_on_merge = false;
        client
            .set_app_settings(s)
            .await
            .expect("restore archive_on_merge");
    });
    j.guard(
        "switched worktree keeps its own open PR or NoPr and is not archived on merge when old queued PR merges unfocused",
        sw_pr_shows_439
            && pr430_merged
            && sw_pr_still_listed
            && sw_pr_still_439
            && sw_pr_server_active
            && sw_no_approval_ready
            && sw_no_opened
            && pr431_merged
            && sw_no_still_listed
            && sw_no_not_merged_panel
            && sw_no_server_active
            && sw_no_status_not_merged,
        json!({
            "swPrShows439": sw_pr_shows_439,
            "pr430Merged": pr430_merged,
            "swPrStillListed": sw_pr_still_listed,
            "swPrStill439": sw_pr_still_439,
            "swPrServerActive": sw_pr_server_active,
            "swNoOpened": sw_no_opened,
            "pr431Merged": pr431_merged,
            "swNoStillListed": sw_no_still_listed,
            "swNoNotMergedPanel": sw_no_not_merged_panel,
            "swNoServerActive": sw_no_server_active,
            "swNoStatusNotMerged": sw_no_status_not_merged,
        }),
    );

    j.step("failed-card drop: 14px drag and direct drop join past failed cards without changing queue or multi-target drags");
    shell.click(&format!("projects-lead:{project}"));
    shell.wait(SETTLE, |d| painted(d, "lead-dock-minimize"));
    shell.click("lead-dock-minimize");
    shell.wait(SETTLE, |d| d["shell"]["lead"]["dock"] == "closed");
    let make_review_ws =
        |j: &mut Journey, title: &str, branch: &'static str, pr: u32, files: &[(&str, &str)]| {
            gh.push_files(&sandbox, branch, "main", files);
            open_pr(&gh.state, branch, ready_pr(pr, "main"));
            create_branch_ws(&io, j, &client, &project, (title, branch, pr), true)
        };
    let d_q1 = make_review_ws(
        &mut j,
        "Queue one",
        "drop-q1",
        450,
        &[("shared1.txt", "q1-a\n"), ("shared2.txt", "q1-b\n")],
    );
    let d_q2 = make_review_ws(&mut j, "Queue two", "drop-q2", 451, &[("dq2.txt", "2\n")]);
    let d_q3 = make_review_ws(&mut j, "Queue three", "drop-q3", 452, &[("dq3.txt", "3\n")]);
    let d_conf = make_review_ws(
        &mut j,
        "Gift cards conflict",
        "drop-conf",
        453,
        &[("shared1.txt", "conf-a\n"), ("shared2.txt", "conf-b\n")],
    );
    let d_fail = make_review_ws(
        &mut j,
        "Check failed card",
        "drop-fail",
        454,
        &[("bad", "fails\n")],
    );
    let _d_ord1 = make_review_ws(
        &mut j,
        "Ordinary one",
        "drop-ord1",
        455,
        &[("do1.txt", "1\n")],
    );
    let d_ord2 = make_review_ws(
        &mut j,
        "Ordinary two",
        "drop-ord2",
        456,
        &[("do2.txt", "2\n")],
    );
    shell.wait(SETTLE, |d| painted(d, &format!("card:{}", d_ord2.id)));

    let now_drop = now_ms();
    let base_drop_line = |out_entries: Vec<MergeEntry>| MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: vec![MergeGroup {
            id: "g-drop".to_string(),
            workstream_ids: vec![d_q1.id.clone(), d_q2.id.clone()],
            needs_ok: None,
        }],
        in_line: vec![
            entry(
                &d_q1,
                MergeEntryState::Checking {
                    since: now_drop - 60_000.0,
                },
                Some("g-drop"),
                false,
                vec![],
                None,
            ),
            entry(
                &d_q2,
                MergeEntryState::Checking {
                    since: now_drop - 60_000.0,
                },
                Some("g-drop"),
                false,
                vec![],
                None,
            ),
            entry(
                &d_q3,
                MergeEntryState::Waiting { place: 3 },
                None,
                true,
                vec![],
                None,
            ),
        ],
        out: out_entries,
    };
    let conflict_entry = entry(
        &d_conf,
        MergeEntryState::Conflict {
            with: Some(MergeParty {
                pr_number: d_q1.pr,
                workstream_id: Some(d_q1.id.clone()),
                title: d_q1.title.clone(),
            }),
            files: vec!["shared1.txt".to_string(), "shared2.txt".to_string()],
            since: now_drop - 30_000.0,
        },
        None,
        false,
        vec![],
        None,
    );
    let failed_entry = entry(
        &d_fail,
        MergeEntryState::Failed {
            check: "cargo test".to_string(),
            output_tail: "BAD FILE".to_string(),
            since: now_drop - 30_000.0,
        },
        None,
        false,
        vec![],
        None,
    );
    let seed_drop = |shell: &mut Shell, lines: Vec<MergeLine>, extra_ids: &[&str]| {
        let mut previews = HashMap::new();
        for id in extra_ids {
            previews.insert(
                (*id).to_string(),
                MergeJoinPreview {
                    target: "main".to_string(),
                    method: MergeMethod::Squash,
                    places: MergePlaces {
                        next: true,
                        after: vec![d_q3.id.clone()],
                    },
                    refusal: None,
                },
            );
        }
        seed_merge_state(
            shell,
            Some(TestMergeState {
                enabled: true,
                lines: HashMap::from([(project.clone(), lines)]),
                previews,
                methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
                refuse_next: None,
                actions: Vec::new(),
            }),
        );
    };

    seed_drop(
        &mut shell,
        vec![base_drop_line(vec![conflict_entry.clone()])],
        &[],
    );
    let rev_one = column(&shell.dump(), "review");
    let first_ord = rev_one[4].clone();
    let second_ord = rev_one[5].clone();
    seed_drop(
        &mut shell,
        vec![base_drop_line(vec![conflict_entry.clone()])],
        &[&first_ord, &second_ord, &d_conf.id],
    );
    shell.nav(|n, _, cx| n.board.read(cx).set_scroll_offsets(0.0, 0.0));
    shell.next_frames(2);

    let first_pt = center_of(&mut shell, &format!("card:{first_ord}"));
    let up_14 = point(first_pt.x, first_pt.y - px(14.0));
    begin_drag(&mut shell, first_pt, up_14);
    let d_up14 = shell.dump();
    let gap_b_up14 = shell.bounds_of("merge-drag-gap");
    let conf_b_up14 = shell.bounds_of(&format!("card:{}", d_conf.id));
    let drag_14_preview = d_up14["shell"]["board"]["mergeLine"]["hoveredSlot"] == json!(3)
        && painted(&d_up14, "merge-drag-gap")
        && painted(&d_up14, "merge-drag-number:4")
        && gap_b_up14
            .zip(conf_b_up14)
            .is_some_and(|(g, c)| g.origin.y < c.origin.y);
    release_drag(&mut shell, up_14);
    let (drag_14_joined, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_q1.id, d_q2.id, d_q3.id, first_ord])
    });

    seed_drop(
        &mut shell,
        vec![base_drop_line(vec![conflict_entry.clone()])],
        &[&first_ord, &second_ord, &d_conf.id],
    );
    let first_pt = center_of(&mut shell, &format!("card:{first_ord}"));
    let conf_b = shell
        .bounds_of(&format!("card:{}", d_conf.id))
        .expect("conf bounds");
    let on_conf_bottom = point(
        conf_b.origin.x + conf_b.size.width * 0.5,
        conf_b.bottom() - px(8.0),
    );
    begin_drag(&mut shell, first_pt, on_conf_bottom);
    let d_on_conf = shell.dump();
    let drop_on_failed_preview = d_on_conf["shell"]["board"]["mergeLine"]["hoveredSlot"]
        == json!(3)
        && painted(&d_on_conf, "merge-drag-gap")
        && painted(&d_on_conf, "merge-drag-number:4");
    release_drag(&mut shell, on_conf_bottom);
    let (drop_on_failed_joined, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_q1.id, d_q2.id, d_q3.id, first_ord])
    });

    seed_drop(
        &mut shell,
        vec![base_drop_line(vec![
            failed_entry.clone(),
            conflict_entry.clone(),
        ])],
        &[],
    );
    let rev_two = column(&shell.dump(), "review");
    let after_two_ord = rev_two[5].clone();
    seed_drop(
        &mut shell,
        vec![base_drop_line(vec![
            failed_entry.clone(),
            conflict_entry.clone(),
        ])],
        &[&after_two_ord],
    );
    let after_two_pt = center_of(&mut shell, &format!("card:{after_two_ord}"));
    let after_two_up14 = point(after_two_pt.x, after_two_pt.y - px(14.0));
    begin_drag(&mut shell, after_two_pt, after_two_up14);
    let two_failed_14_preview = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"]
        == json!(3)
        && painted(&shell.dump(), "merge-drag-number:4");
    release_drag(&mut shell, after_two_up14);
    let (two_failed_14_joined, _) = shell.wait(Duration::from_secs(5), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"]
            == json!([d_q1.id, d_q2.id, d_q3.id, after_two_ord])
    });

    seed_drop(
        &mut shell,
        vec![base_drop_line(vec![conflict_entry.clone()])],
        &[&first_ord, &second_ord, &d_conf.id],
    );
    let second_pt = center_of(&mut shell, &format!("card:{second_ord}"));
    let second_up14 = point(second_pt.x, second_pt.y - px(14.0));
    begin_drag(&mut shell, second_pt, second_up14);
    let second_ord_not_joined =
        shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null();
    release_drag(&mut shell, second_up14);

    let q3_pt = center_of(&mut shell, &format!("card:{}", d_q3.id));
    let conf_b = shell
        .bounds_of(&format!("card:{}", d_conf.id))
        .expect("conf bounds for q3");
    let below_q3 = point(
        conf_b.origin.x + conf_b.size.width * 0.5,
        conf_b.bottom() - px(8.0),
    );
    begin_drag(&mut shell, q3_pt, below_q3);
    let in_line_drag_below_none =
        shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null();
    release_drag(&mut shell, below_q3);

    let conf_pt = center_of(&mut shell, &format!("card:{}", d_conf.id));
    let conf_up14 = point(conf_pt.x, conf_pt.y - px(14.0));
    begin_drag(&mut shell, conf_pt, conf_up14);
    let failed_self_up_ok = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"] == json!(3);
    release_drag(&mut shell, conf_up14);

    seed_drop(
        &mut shell,
        vec![base_drop_line(vec![conflict_entry.clone()])],
        &[&first_ord, &second_ord, &d_conf.id],
    );
    let q1_pt = center_of(&mut shell, &format!("card:{}", d_q1.id));
    let first_pt = center_of(&mut shell, &format!("card:{first_ord}"));
    begin_drag(&mut shell, first_pt, q1_pt);
    let locked_still_refused = shell.dump()["shell"]["board"]["mergeLine"]["refusedDrop"]
        == json!(true)
        && shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null();
    release_drag(&mut shell, q1_pt);

    let main_two_q = MergeLine {
        project_path: project.clone(),
        target: "main".to_string(),
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: vec![
            entry(
                &d_q1,
                MergeEntryState::Waiting { place: 1 },
                None,
                true,
                vec![&d_q2.id],
                None,
            ),
            entry(
                &d_q2,
                MergeEntryState::Waiting { place: 2 },
                None,
                true,
                vec![&d_q1.id],
                None,
            ),
        ],
        out: Vec::new(),
    };
    let release_two_q = MergeLine {
        project_path: project.clone(),
        target: "release".to_string(),
        state: MergeLineState::Running,
        groups: Vec::new(),
        in_line: vec![entry(
            &d_q3,
            MergeEntryState::Waiting { place: 1 },
            None,
            true,
            vec![],
            None,
        )],
        out: vec![conflict_entry.clone()],
    };
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![main_two_q, release_two_q])]),
            previews: HashMap::from([(
                first_ord.clone(),
                MergeJoinPreview {
                    target: "main".to_string(),
                    method: MergeMethod::Squash,
                    places: MergePlaces {
                        next: true,
                        after: vec![d_q1.id.clone(), d_q2.id.clone()],
                    },
                    refusal: None,
                },
            )]),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let first_pt = center_of(&mut shell, &format!("card:{first_ord}"));
    let conf_b_rel = shell
        .bounds_of(&format!("card:{}", d_conf.id))
        .expect("release conf bounds");
    let on_rel_conf = point(
        conf_b_rel.origin.x + conf_b_rel.size.width * 0.5,
        conf_b_rel.bottom() - px(8.0),
    );
    begin_drag(&mut shell, first_pt, on_rel_conf);
    let other_target_failed_ignored =
        shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null();
    release_drag(&mut shell, on_rel_conf);

    j.guard(
        "14px upward drag and direct drop over failed cards join at queue end without changing other drags",
        drag_14_preview
            && drag_14_joined
            && drop_on_failed_preview
            && drop_on_failed_joined
            && two_failed_14_preview
            && two_failed_14_joined
            && second_ord_not_joined
            && in_line_drag_below_none
            && failed_self_up_ok
            && locked_still_refused
            && other_target_failed_ignored,
        json!({
            "drag14Preview": drag_14_preview,
            "drag14Joined": drag_14_joined,
            "dropOnFailedPreview": drop_on_failed_preview,
            "dropOnFailedJoined": drop_on_failed_joined,
            "twoFailed14Preview": two_failed_14_preview,
            "twoFailed14Joined": two_failed_14_joined,
            "secondOrdNotJoined": second_ord_not_joined,
            "inLineDragBelowNone": in_line_drag_below_none,
            "failedSelfUpOk": failed_self_up_ok,
            "lockedStillRefused": locked_still_refused,
            "otherTargetFailedIgnored": other_target_failed_ignored,
        }),
    );

    j.step("live engine: rejoined conflict, failed, and blocked cards keep their status until retried or PR gets a new head");
    seed_merge_state(&mut shell, None);
    let hold_file = gh.repo.with_file_name("hold-check");
    let _ = std::fs::remove_file(&hold_file);
    gh.settings(Some(LIVE_CHECK));
    io.handle()
        .block_on(client.set_scripts(
            project.clone(),
            ScriptSettings {
                check: Some(LIVE_CHECK.to_string()),
                ..Default::default()
            },
        ))
        .expect("approve live check for rejoin");

    let d_blk = make_review_ws(
        &mut j,
        "Blocked review card",
        "drop-blk",
        457,
        &[("dblk.txt", "b\n")],
    );
    open_pr(
        &gh.state,
        "drop-blk",
        FakePr {
            base: "main",
            merge_state: "BLOCKED",
            review_decision: "REVIEW_REQUIRED",
            ..FakePr::new(457, "OPEN")
        },
    );

    std::fs::write(&hold_file, "hold").expect("create hold-check");
    let unapproved_check = "exit 1";
    gh.settings(Some(unapproved_check));
    io.handle().block_on(async {
        client
            .join_merge_line(d_q1.id.clone(), MergePlace::Back, None)
            .await
            .expect("join d_q1");
        client
            .join_merge_line(d_conf.id.clone(), MergePlace::Back, None)
            .await
            .expect("join d_conf");
    });
    let (stopped_with_both, _) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_q1.id, d_conf.id])
            && d["shell"]["board"]["mergeLine"]["stopDetail"] == json!(unapproved_check)
    });
    assert!(
        stopped_with_both,
        "the queue tests nothing until both joined"
    );
    gh.settings(Some(LIVE_CHECK));
    io.handle()
        .block_on(client.resume_merge_line(project.clone(), "main".to_string(), None))
        .expect("resume with both in the queue");
    let (conf_went_out, _) = shell.wait(Duration::from_secs(60), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_q1.id])
            && painted(d, &format!("card-merge-detail:{}", d_conf.id))
            && io
                .handle()
                .block_on(client.list_merge_lines(project.clone()))
                .ok()
                .and_then(|ls| ls.into_iter().next())
                .is_some_and(|l| {
                    l.in_line.iter().any(|e| {
                        e.workstream_id == d_q1.id
                            && matches!(e.state, MergeEntryState::Checking { .. })
                    })
                })
    });

    io.handle()
        .block_on(client.join_merge_line(d_conf.id.clone(), MergePlace::Back, None))
        .expect("rejoin d_conf");
    let (conf_rejoined_in_line, d_rejoined) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_q1.id, d_conf.id])
            && painted(d, &format!("merge-number:{}:2", d_conf.id))
    });
    let conf_lines = io
        .handle()
        .block_on(client.list_merge_lines(project.clone()))
        .expect("list lines after conf rejoin");
    let conf_foot_rejoined =
        hyprlayer_desktop::state::merge_line::find_entry(&conf_lines, &d_conf.id)
            .map(|m| hyprlayer_desktop::state::merge_line::merge_foot(m, now_ms()));
    let conf_keeps_text = conf_foot_rejoined
        .as_ref()
        .is_some_and(|f| f.text == "Conflict: 2 files" && f.detail_trigger)
        && painted(&d_rejoined, &format!("card-merge-detail:{}", d_conf.id));
    let conf_popover_rejoined = if painted(&d_rejoined, &format!("card-merge-detail:{}", d_conf.id))
    {
        shell.click(&format!("card-merge-detail:{}", d_conf.id));
        let (opened, d_pop) = shell.wait(Duration::from_secs(5), |d| painted(d, "merge-detail"));
        let pop = &d_pop["shell"]["board"]["mergeLine"]["detailPopover"];
        let ok = opened
            && pop["stateLabel"] == json!(format!("Conflicts with {}", d_q1.title))
            && pop["body"]["kind"] == json!("files")
            && pop["body"]["files"] == json!(["shared1.txt", "shared2.txt"]);
        shell.key("escape");
        shell.wait(Duration::from_secs(5), |d| !painted(d, "merge-detail"));
        ok
    } else {
        false
    };

    std::fs::write(d_conf.worktree.join("extra.txt"), "ok\n").expect("write extra");
    sandbox.git(&d_conf.worktree, &["add", "extra.txt"]);
    sandbox.git(&d_conf.worktree, &["commit", "--quiet", "-m", "new head"]);
    sandbox.git(
        &d_conf.worktree,
        &["push", "--quiet", "origin", "drop-conf"],
    );
    let pushed_head = sandbox.git(&d_conf.worktree, &["rev-parse", "HEAD"]);
    let refreshed_pr = io
        .handle()
        .block_on(client.attach_workstream_pr(d_conf.id.clone(), d_conf.pr))
        .expect("refresh d_conf pr");
    assert_eq!(
        refreshed_pr.as_ref().map(|p| p.head_ref_oid.as_str()),
        Some(pushed_head.as_str()),
        "attach_workstream_pr saw pushed head"
    );
    let (new_head_cleared, _) = shell.wait(Duration::from_secs(15), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_q1.id, d_conf.id])
            && !painted(d, &format!("card-merge-detail:{}", d_conf.id))
    });
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(d_conf.id.clone()));

    let _ = std::fs::remove_file(&hold_file);
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(d_q1.id.clone()));
    shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
    });

    io.handle().block_on(async {
        client
            .join_merge_line(d_fail.id.clone(), MergePlace::Back, None)
            .await
            .expect("join d_fail");
        client
            .join_merge_line(d_blk.id.clone(), MergePlace::Back, None)
            .await
            .expect("join d_blk");
    });
    let (fail_and_blk_out, _) = shell.wait(Duration::from_secs(60), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([])
            && painted(d, &format!("card-merge-detail:{}", d_fail.id))
    });

    std::fs::write(&hold_file, "hold").expect("create hold-check 2");
    io.handle().block_on(async {
        client
            .join_merge_line(d_q2.id.clone(), MergePlace::Back, None)
            .await
            .expect("join d_q2");
    });
    shell.wait(SETTLE, |_| {
        io.handle()
            .block_on(client.list_merge_lines(project.clone()))
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .is_some_and(|l| {
                l.in_line.iter().any(|e| {
                    e.workstream_id == d_q2.id
                        && matches!(e.state, MergeEntryState::Checking { .. })
                })
            })
    });
    io.handle().block_on(async {
        client
            .join_merge_line(d_fail.id.clone(), MergePlace::Back, None)
            .await
            .expect("rejoin d_fail");
        client
            .join_merge_line(d_blk.id.clone(), MergePlace::Back, None)
            .await
            .expect("rejoin d_blk");
    });
    let (fail_blk_rejoined, d_fb) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_q2.id, d_fail.id, d_blk.id])
    });
    let fb_lines = io
        .handle()
        .block_on(client.list_merge_lines(project.clone()))
        .expect("list lines after fail/blk rejoin");
    let fail_keeps_text = hyprlayer_desktop::state::merge_line::find_entry(&fb_lines, &d_fail.id)
        .map(|m| hyprlayer_desktop::state::merge_line::merge_foot(m, now_ms()))
        .is_some_and(|f| f.text == "Check failed" && f.detail_trigger)
        && painted(&d_fb, &format!("card-merge-detail:{}", d_fail.id));
    let blk_keeps_text = hyprlayer_desktop::state::merge_line::find_entry(&fb_lines, &d_blk.id)
        .map(|m| hyprlayer_desktop::state::merge_line::merge_foot(m, now_ms()))
        .is_some_and(|f| f.text == "Needs review");

    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(d_blk.id.clone()));
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(d_q2.id.clone()));
    let (retried_cleared, _) = shell.wait(Duration::from_secs(30), |d| {
        d["shell"]["board"]["mergeLine"]["inLine"] == json!([d_fail.id])
            && !painted(d, &format!("card-merge-detail:{}", d_fail.id))
            && io
                .handle()
                .block_on(client.list_merge_lines(project.clone()))
                .ok()
                .and_then(|ls| ls.into_iter().next())
                .is_some_and(|l| {
                    l.in_line.iter().any(|e| {
                        e.workstream_id == d_fail.id
                            && matches!(e.state, MergeEntryState::Checking { .. })
                    })
                })
    });
    let _ = std::fs::remove_file(&hold_file);
    let _ = io
        .handle()
        .block_on(client.take_out_merge_entry(d_fail.id.clone()));

    j.guard(
        "rejoined conflict, check-failed, and blocked cards keep failure text and popover until retried or PR gets a new head",
        conf_went_out
            && conf_rejoined_in_line
            && conf_keeps_text
            && conf_popover_rejoined
            && new_head_cleared
            && fail_and_blk_out
            && fail_blk_rejoined
            && fail_keeps_text
            && blk_keeps_text
            && retried_cleared,
        json!({
            "confWentOut": conf_went_out,
            "confRejoinedInLine": conf_rejoined_in_line,
            "confKeepsText": conf_keeps_text,
            "confPopoverRejoined": conf_popover_rejoined,
            "newHeadCleared": new_head_cleared,
            "failAndBlkOut": fail_and_blk_out,
            "failBlkRejoined": fail_blk_rejoined,
            "failKeepsText": fail_keeps_text,
            "blkKeepsText": blk_keeps_text,
            "retriedCleared": retried_cleared,
        }),
    );

    j.finish();
    shell.quit();
    let _ = (Instant::now(), MergeHold::RateLimited);
}

#[cfg(feature = "render-capture")]
mod capture {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use gpui::{
        AppContext as _, Entity, HeadlessAppContext, Modifiers, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, WindowHandle, point,
        px, size,
    };
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::models::{
        MergeApproval, MergeHold, MergeJoinPreview, MergeLineState, MergeMethod, MergePlaces,
        MergeRefusal, MergeStop,
    };
    use hyprlayer_desktop::appearance::ThemeMode;
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::drive;
    use hyprlayer_desktop::io::Io;
    use hyprlayer_desktop::navigation::Route;
    use hyprlayer_desktop::shell;
    use hyprlayer_desktop::state::merge_line::TestMergeState;
    use hyprlayer_e2e::desktop::{painted, settle};
    use hyprlayer_e2e::fake_gh::{FakePr, open_pr};
    use hyprlayer_e2e::flows::onboard_and_import;
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{Journey, Sandbox, Server, Value};
    use hyprlayer_ui::track::Tracker;

    use super::{
        SETTLE, create_branch_ws, not_yet_pr, now_ms, passing_ci, sample_main_line,
        sample_needs_ok_line, sample_unshown_states_line, stage_repo,
    };

    fn headless_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        {
            std::sync::Arc::new(gpui_apple::AppleTextSystem::new())
        }
        #[cfg(not(target_os = "macos"))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    fn save_png(image: &image::RgbaImage, path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create screenshot dir");
        }
        image.save(path).expect("save screenshot png");
    }

    struct HeadlessShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        proxy: Proxy,
    }

    impl HeadlessShell {
        fn open(io: &Io, sandbox: &Sandbox, width: f32, height: f32) -> Self {
            let proxy_dir = sandbox.root.join("cap-proxy");
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            let dir = sandbox.root.join("cap-desktop");
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let config = settle(
                Config::new(
                    "ai.brightblock.hyprlayer.e2e".into(),
                    paths,
                    Some(Target::LocalProfile(proxy_dir)),
                )
                .expect("prepare capture profile"),
            );
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io = io.clone();
            let window = cx
                .open_window(size(px(width), px(height)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            cx.run_until_parked();
            Self {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                proxy,
            }
        }

        fn dump(&mut self) -> Value {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            self.cx.run_until_parked();
            let desktop = self.desktop.clone();
            self.cx.read_entity(&desktop, |d, cx| d.dump(cx))
        }

        fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + within;
            loop {
                let d = self.dump();
                if done(&d) {
                    return d;
                }
                assert!(Instant::now() < deadline, "capture wait timed out");
                std::thread::sleep(Duration::from_millis(50));
                self.cx.advance_clock(Duration::from_millis(50));
            }
        }

        fn click(&mut self, id: &str) {
            self.dump();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Left, cx)
            });
            self.cx.run_until_parked();
        }

        fn right_click(&mut self, id: &str) {
            self.dump();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Right, cx)
            });
            self.cx.run_until_parked();
        }

        fn key(&mut self, ks: &str) {
            let os = if cfg!(target_os = "macos") {
                gpui::OperatingSystem::Mac
            } else {
                gpui::OperatingSystem::Linux
            };
            let k = gpui::Keystroke::parse_with_os(ks, os).expect("keystroke");
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.dispatch_keystroke(k, cx)
            });
            self.cx.run_until_parked();
        }

        fn bounds(&mut self, id: &str) -> gpui::Bounds<gpui::Pixels> {
            self.dump();
            self.cx
                .update(|cx| Tracker::find(cx, id))
                .expect("tracked bounds")
        }

        fn dispatch(&mut self, events: impl IntoIterator<Item = PlatformInput>) {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                for event in events {
                    window.dispatch_event(event, cx);
                }
            });
            self.cx.run_until_parked();
        }

        fn set_theme(&mut self, mode: ThemeMode) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(|a| a.set_theme(mode), cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn set_state(&mut self, state: Option<TestMergeState>) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.services
                    .merge_lines
                    .update(cx, |ml, cx| ml.set_test_state(state, cx));
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn save(&mut self, out: &Path, name: &str) -> image::RgbaImage {
            self.cx.advance_clock(Duration::from_millis(200));
            self.dump();
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            save_png(&image, &out.join(format!("{name}.png")));
            image
        }

        fn save_pair(&mut self, out: &Path, stem: &str) -> (image::RgbaImage, image::RgbaImage) {
            self.set_theme(ThemeMode::Dark);
            let dark = self.save(out, &format!("{stem}-dark"));
            self.set_theme(ThemeMode::Light);
            let light = self.save(out, &format!("{stem}-light"));
            self.set_theme(ThemeMode::Dark);
            (dark, light)
        }
    }

    fn save_zoomed_crop(
        img: &image::RgbaImage,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        scale: u32,
        path: &Path,
    ) {
        let x = x.min(img.width().saturating_sub(1));
        let y = y.min(img.height().saturating_sub(1));
        let w = w.min(img.width() - x);
        let h = h.min(img.height() - y);
        let cropped = image::imageops::crop_imm(img, x, y, w, h).to_image();
        let zoomed = image::imageops::resize(
            &cropped,
            w * scale,
            h * scale,
            image::imageops::FilterType::Nearest,
        );
        save_png(&zoomed, path);
    }

    pub fn run(io: &Io) {
        let out =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/e2e/merge-line-pics");
        let mut sandbox = Sandbox::new();
        let gh = stage_repo(&mut sandbox);
        let mut j = Journey::new("gpui_merge_line_capture", &sandbox);

        let specs: [(&str, &'static str, &'static str, u32); 7] = [
            ("Cart totals rounding", "cart-totals", "main", 412),
            ("Saved addresses", "saved-addresses", "main", 415),
            ("Guest checkout", "guest-checkout", "main", 420),
            ("Order history page", "order-history", "main", 417),
            ("Search filters", "search-filters", "main", 409),
            ("Checkout retries", "checkout-retries", "main", 421),
            ("Gift cards", "gift-cards", "main", 418),
        ];
        for (_, branch, base, pr_num) in specs {
            gh.push(&sandbox, branch, base);
            open_pr(
                &gh.state,
                branch,
                FakePr {
                    base,
                    merge_state: "CLEAN",
                    review_decision: "APPROVED",
                    checks: passing_ci(),
                    ..FakePr::new(pr_num, "OPEN")
                },
            );
        }

        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sandbox, &gh.repo));
        let mut ws = Vec::new();
        for (title, branch, _, pr_num) in specs {
            ws.push(create_branch_ws(
                io,
                &mut j,
                &client,
                &project,
                (title, branch, pr_num),
                true,
            ));
        }

        let mut shell = HeadlessShell::open(io, &sandbox, 1440.0, 900.0);
        let tile = format!("projects:{project}");
        shell.wait(SETTLE, |d| painted(d, &tile));
        shell.click(&tile);
        let card0 = format!("card:{}", ws[0].id);
        shell.wait(SETTLE, |d| painted(d, &card0));

        let now = now_ms();
        let mut previews = HashMap::new();
        previews.insert(
            ws[6].id.clone(),
            MergeJoinPreview {
                target: "main".to_string(),
                method: MergeMethod::Squash,
                places: MergePlaces {
                    next: true,
                    after: vec![ws[2].id.clone(), ws[3].id.clone(), ws[4].id.clone()],
                },
                refusal: None,
            },
        );
        let make_state = |line| TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![line])]),
            previews: previews.clone(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        };

        shell.set_state(Some(make_state(sample_main_line(&project, &ws, now))));
        shell.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(600.0), px(100.0)),
            pressed_button: None,
            modifiers: Modifiers::default(),
        })]);
        let (main_dark, main_light) = shell.save_pair(&out, "board-main");
        let review_card = shell.bounds(&format!("card:{}", ws[0].id));
        let crop_x = ((f32::from(review_card.origin.x) - 24.0).max(0.0) * 2.0) as u32;
        let crop_y = ((f32::from(review_card.origin.y) - 8.0).max(0.0) * 2.0) as u32;
        save_zoomed_crop(
            &main_dark,
            crop_x,
            crop_y,
            160,
            700,
            2,
            &out.join("board-line-closeup-dark.png"),
        );
        save_zoomed_crop(
            &main_light,
            crop_x,
            crop_y,
            160,
            700,
            2,
            &out.join("board-line-closeup-light.png"),
        );

        shell.right_click(&format!("card:{}", ws[3].id));
        shell.wait(SETTLE, |d| painted(d, "menu:merge-next"));
        let after_b = shell.bounds("menu:merge-after");
        shell.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
            position: point(
                after_b.origin.x + after_b.size.width * 0.5,
                after_b.origin.y + after_b.size.height * 0.5,
            ),
            pressed_button: None,
            modifiers: Modifiers::default(),
        })]);
        let sub_item = format!("menu:merge-after:{}", ws[2].id);
        shell.wait(SETTLE, |d| painted(d, &sub_item));
        shell.save_pair(&out, "board-menu-waiting");
        shell.key("escape");

        shell.right_click(&format!("card:{}", ws[6].id));
        shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
        shell.save_pair(&out, "board-menu-new");
        shell.key("escape");

        shell.right_click(&format!("card:{}", ws[0].id));
        shell.wait(SETTLE, |d| painted(d, "menu:merge-take-out"));
        shell.save_pair(&out, "board-menu-checking");
        shell.key("escape");

        let drag_from_b = shell.bounds(&format!("card:{}", ws[3].id));
        let drag_to_b = shell.bounds(&format!("card:{}", ws[2].id));
        let from = point(
            drag_from_b.origin.x + drag_from_b.size.width * 0.5,
            drag_from_b.origin.y + drag_from_b.size.height * 0.5,
        );
        let to = point(
            drag_to_b.origin.x + drag_to_b.size.width * 0.5,
            drag_to_b.origin.y + px(8.0),
        );
        let mid = point((from.x + to.x) * 0.5, (from.y + to.y) * 0.5);
        shell.dispatch([
            PlatformInput::MouseMove(MouseMoveEvent {
                position: from,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: from,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: mid,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: to,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
        ]);
        shell.wait(SETTLE, |d| painted(d, "merge-drag-gap"));
        shell.save_pair(&out, "board-drag");
        shell.dispatch([PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: to,
            modifiers: Modifiers::default(),
            click_count: 1,
        })]);
        shell.save_pair(&out, "board-moved");

        shell.click("projects-filter");
        shell.wait(SETTLE, |d| painted(d, "menu:filter:merge"));
        shell.save_pair(&out, "sidebar-filter-menu");
        shell.click("menu:filter:merge");
        shell.wait(SETTLE, |d| painted(d, "projects-filter-bar"));
        shell.save_pair(&out, "sidebar-filter-active");
        shell.click("projects-filter-clear");
        shell.wait(SETTLE, |d| !painted(d, "projects-filter-bar"));

        shell.set_state(Some(make_state(sample_needs_ok_line(&project, &ws, now))));
        shell.wait(SETTLE, |d| {
            painted(d, &format!("card-merge-ok:{}", ws[0].id))
        });
        let (ok_dark, _) = shell.save_pair(&out, "board-needs-ok");
        let wait_card = shell.bounds(&format!("card:{}", ws[0].id));
        let ok_x = ((f32::from(wait_card.origin.x) - 24.0).max(0.0) * 2.0) as u32;
        let ok_y = ((f32::from(wait_card.origin.y) - 8.0).max(0.0) * 2.0) as u32;
        save_zoomed_crop(
            &ok_dark,
            ok_x,
            ok_y,
            160,
            420,
            2,
            &out.join("board-needs-ok-closeup-dark.png"),
        );

        shell.set_state(Some(make_state(sample_unshown_states_line(
            &project,
            &ws,
            MergeLineState::Held {
                hold: MergeHold::RateLimited,
                detail: String::new(),
                retry_at: None,
            },
            now,
        ))));
        shell.save_pair(&out, "board-held-waits-blocked");

        shell.set_state(Some(make_state(sample_unshown_states_line(
            &project,
            &ws,
            MergeLineState::Stopped {
                stop: MergeStop::TargetChanged,
                detail: String::new(),
                since: now - 60_000.0,
                approval: None,
            },
            now,
        ))));
        shell.save_pair(&out, "board-stopped");

        shell.set_state(Some(make_state(sample_unshown_states_line(
            &project,
            &ws,
            MergeLineState::Stopped {
                stop: MergeStop::CheckChanged,
                detail: "cargo fmt --all --check\ncargo clippy --workspace --all-targets -- -D warnings\ncargo nextest run -p storefront-e2e".to_string(),
                since: now - 60_000.0,
                approval: Some(MergeApproval("tok-check-1".to_string())),
            },
            now,
        ))));
        shell.save_pair(&out, "board-check-changed");

        shell.set_state(Some(make_state(sample_unshown_states_line(
            &project,
            &ws,
            MergeLineState::CheckingTarget {
                since: now - 30_000.0,
            },
            now,
        ))));
        shell.save_pair(&out, "board-checking-target");

        let mut item12_failed = sample_main_line(&project, &ws, now);
        item12_failed.out = vec![super::entry(
            &ws[5],
            hyprlayer_core::models::MergeEntryState::Failed {
                check: "cargo test".to_string(),
                output_tail: "Running tests/checkout.rs\nrunning 4 tests\ntest totals_include_tax ... ok\ntest empty_cart_is_refused ... ok\ntest retries_twice_then_gives_up ... FAILED\ntest saved_address_is_reused ... ok\n\n---- retries_twice_then_gives_up ----\ntests/checkout.rs:88:\nexpected 2 attempts, got 3\nrequest: POST https://payments.storefront.test/v1/charges?cart=8f41c2&idempotency_key=retry-3-8f41c2-a7d0-4e19-bb52-6f0c1d9e7a34&currency=usd timed out after 5000ms\n\nfailures:\n    retries_twice_then_gives_up\n\ntest result: FAILED. 3 passed; 1 failed; finished in 5.31s".to_string(),
                since: now - 2.0 * 60_000.0,
            },
            None,
            false,
            vec![],
            None,
        )];
        shell.set_state(Some(make_state(item12_failed)));
        shell.set_theme(ThemeMode::Dark);
        shell.save(&out, "item12-failed-card-dark");
        shell.click(&format!("card-merge-detail:{}", ws[5].id));
        shell.wait(SETTLE, |d| painted(d, "merge-detail"));
        shell.save(&out, "item12-failed-output-dark");
        shell.key("escape");
        shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

        let mut item12_conflict = sample_main_line(&project, &ws, now);
        item12_conflict.out = vec![super::entry(
            &ws[5],
            hyprlayer_core::models::MergeEntryState::Conflict {
                with: Some(hyprlayer_core::models::MergeParty {
                    pr_number: ws[1].pr,
                    workstream_id: Some(ws[1].id.clone()),
                    title: ws[1].title.clone(),
                }),
                files: vec![
                    "src/checkout/session.ts".to_string(),
                    "src/checkout/address-form.tsx".to_string(),
                    "tests/checkout/session.test.ts".to_string(),
                ],
                since: now - 2.0 * 60_000.0,
            },
            None,
            false,
            vec![],
            None,
        )];
        shell.set_state(Some(make_state(item12_conflict)));
        shell.save(&out, "item12-conflict-card-dark");
        shell.click(&format!("card-merge-detail:{}", ws[5].id));
        shell.wait(SETTLE, |d| painted(d, "merge-detail"));
        shell.save(&out, "item12-conflict-files-dark");
        shell.key("escape");
        shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

        let mut item12_target = sample_main_line(&project, &ws, now);
        item12_target.state = MergeLineState::Stopped {
            stop: MergeStop::TargetFails,
            detail: "Running tests/checkout.rs\nrunning 4 tests\ntest totals_include_tax ... ok\ntest empty_cart_is_refused ... ok\ntest retries_twice_then_gives_up ... FAILED\ntest saved_address_is_reused ... ok\n\n---- retries_twice_then_gives_up ----\ntests/checkout.rs:88:\nexpected 2 attempts, got 3\n\nfailures:\n    retries_twice_then_gives_up\n\ntest result: FAILED. 3 passed; 1 failed; finished in 5.31s".to_string(),
            since: now - 2.0 * 60_000.0,
            approval: None,
        };
        item12_target.groups.clear();
        item12_target.in_line[0].state =
            hyprlayer_core::models::MergeEntryState::Waiting { place: 1 };
        item12_target.in_line[1].state =
            hyprlayer_core::models::MergeEntryState::Waiting { place: 2 };
        item12_target.in_line[2].github_checks_pending = true;
        item12_target.out.clear();
        shell.set_state(Some(make_state(item12_target.clone())));
        shell.click(&format!("card-merge-detail:{}", ws[0].id));
        shell.wait(SETTLE, |d| painted(d, "merge-detail"));
        shell.save(&out, "item12-target-and-github-checks-dark");
        shell.key("escape");
        shell.wait(SETTLE, |d| !painted(d, "merge-detail"));

        shell.set_state(Some(make_state(sample_main_line(&project, &ws, now))));
        shell.click(&format!("workstreams:{}", ws[6].id));
        shell.wait(SETTLE, |d| painted(d, "changes-pr-merge"));
        shell.click("changes-pr-merge");
        shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
        shell.save_pair(&out, "workstream-merge");

        shell.click("changes-pr-merge:squash");
        shell.wait(SETTLE, |d| {
            d["shell"]["changes"]["pr"]["merge"]["inLine"].is_string()
        });
        shell.click("changes-pr-merge");
        shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:take-out"));
        shell.save_pair(&out, "workstream-in-line");
        shell.key("escape");

        shell.set_state(None);
        let nav = shell
            .cx
            .read_entity(&shell.desktop, |d, _| d.navigation.clone());
        let p = project.clone();
        let _ = shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                nav.update(cx, |n, cx| {
                    n.go(Route::project(&p), cx);
                    n.project_settings(&p, window, cx);
                });
            });
        shell.wait(SETTLE, |d| {
            painted(d, "psettings-script:check") && painted(d, "psettings-nav:merge")
        });
        shell.save_pair(&out, "project-settings-scripts");
        let scripts_b = shell.bounds("psettings-scripts");
        shell.dispatch([PlatformInput::Scroll(ScrollEvent {
            position: point(
                scripts_b.origin.x + scripts_b.size.width * 0.5,
                scripts_b.origin.y + px(200.0),
            ),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-300.0))),
            ..Default::default()
        })]);
        shell.save_pair(&out, "project-settings-scripts-check");
        shell.click("psettings-nav:merge");
        shell.wait(SETTLE, |d| painted(d, "psettings-merge"));
        shell.save_pair(&out, "project-settings-merge");
        shell.key("escape");
        shell.wait(SETTLE, |d| painted(d, &card0));

        let _ = shell.cx.update_window(shell.window.into(), |_, window, _| {
            window.resize(size(px(1180.0), px(620.0)));
        });
        shell.cx.run_until_parked();
        let mut ten_plus = sample_main_line(&project, &ws, now);
        for extra in 5..12u32 {
            let mut e = super::entry(
                &ws[2],
                hyprlayer_core::models::MergeEntryState::Waiting { place: extra + 1 },
                None,
                true,
                vec![],
                None,
            );
            e.workstream_id = format!("extra-ws-{extra}");
            ten_plus.in_line.push(e);
        }
        ten_plus.in_line.push(super::entry(
            &ws[5],
            hyprlayer_core::models::MergeEntryState::Waiting { place: 13 },
            None,
            true,
            vec![],
            None,
        ));
        ten_plus.out.clear();
        shell.set_state(Some(make_state(ten_plus)));
        shell.set_theme(ThemeMode::Dark);
        let rev_b = shell.bounds("column:review");
        shell.dispatch([PlatformInput::Scroll(ScrollEvent {
            position: point(
                rev_b.origin.x + rev_b.size.width * 0.5,
                rev_b.origin.y + rev_b.size.height * 0.5,
            ),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-400.0))),
            ..Default::default()
        })]);
        shell.save(&out, "board-narrow-1180-two-digit-dark");
        shell.set_state(Some(make_state(item12_target)));
        shell.click(&format!("card-merge-detail:{}", ws[0].id));
        shell.wait(SETTLE, |d| painted(d, "merge-detail"));
        shell.save(&out, "item12-narrow-1180-dark");
        shell.key("escape");

        let _ = shell.cx.update_window(shell.window.into(), |_, window, _| {
            window.resize(size(px(1440.0), px(900.0)));
        });
        shell.cx.run_until_parked();
        shell.set_theme(ThemeMode::Dark);

        let mut r2_drag = sample_main_line(&project, &ws, now);
        r2_drag.groups[0].workstream_ids = vec![ws[0].id.clone()];
        r2_drag.in_line[0].state = hyprlayer_core::models::MergeEntryState::Checking {
            since: now - 30_000.0,
        };
        r2_drag.in_line[0].places = MergePlaces::default();
        r2_drag.in_line[1].state = hyprlayer_core::models::MergeEntryState::Waiting { place: 2 };
        r2_drag.in_line[1].group_id = None;
        r2_drag.in_line[1].places = MergePlaces {
            next: true,
            after: vec![ws[2].id.clone(), ws[3].id.clone()],
        };
        r2_drag.in_line[2].places = MergePlaces {
            next: true,
            after: vec![ws[1].id.clone(), ws[3].id.clone()],
        };
        r2_drag.in_line[3].places = MergePlaces {
            next: true,
            after: vec![ws[1].id.clone(), ws[2].id.clone()],
        };
        shell.set_state(Some(make_state(r2_drag.clone())));
        let b_from = shell.bounds(&format!("card:{}", ws[3].id));
        let b_ws1 = shell.bounds(&format!("card:{}", ws[1].id));
        let from_p = point(
            b_from.origin.x + b_from.size.width * 0.5,
            b_from.origin.y + b_from.size.height * 0.5,
        );
        let over_p = point(
            b_ws1.origin.x + b_ws1.size.width * 0.5,
            b_ws1.origin.y + px(8.0),
        );
        shell.dispatch([
            PlatformInput::MouseMove(MouseMoveEvent {
                position: from_p,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: from_p,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: over_p,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
        ]);
        shell.wait(SETTLE, |d| painted(d, "merge-drag-gap"));
        let mut r2_drag_after = sample_main_line(&project, &ws, now);
        r2_drag_after.groups.clear();
        r2_drag_after.in_line = vec![
            super::entry(
                &ws[1],
                hyprlayer_core::models::MergeEntryState::Waiting { place: 1 },
                None,
                true,
                vec![ws[2].id.as_str(), ws[3].id.as_str()],
                None,
            ),
            super::entry(
                &ws[2],
                hyprlayer_core::models::MergeEntryState::Waiting { place: 2 },
                None,
                true,
                vec![ws[1].id.as_str(), ws[3].id.as_str()],
                None,
            ),
            super::entry(
                &ws[3],
                hyprlayer_core::models::MergeEntryState::Waiting { place: 3 },
                None,
                true,
                vec![ws[1].id.as_str(), ws[2].id.as_str()],
                None,
            ),
        ];
        r2_drag_after.out = vec![super::entry(
            &ws[0],
            hyprlayer_core::models::MergeEntryState::Merged { at: now },
            None,
            false,
            vec![],
            None,
        )];
        shell.set_state(Some(make_state(r2_drag_after)));
        let b_ws1_new = shell.bounds(&format!("card:{}", ws[1].id));
        let over_after_ws1 = point(
            b_ws1_new.origin.x + b_ws1_new.size.width * 0.5,
            b_ws1_new.bottom() + px(4.0),
        );
        shell.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
            position: over_after_ws1,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        })]);
        shell.wait(SETTLE, |d| painted(d, "merge-drag-gap"));
        shell.save(&out, "round2-item1-mid-drag-recomputed-dark");
        shell.dispatch([PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: over_after_ws1,
            modifiers: Modifiers::default(),
            click_count: 1,
        })]);
        shell.key("escape");

        shell.set_state(Some(make_state(sample_needs_ok_line(&project, &ws, now))));
        shell.click("board-view-triage");
        shell.wait(SETTLE, |d| d["shell"]["board"]["view"] == "triage");
        shell.save(&out, "round2-item4-triage-needs-ok-dark");
        shell.click("board-view-table");
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["view"] == "table" && painted(d, "table-rows-workstreams")
        });
        shell.click("table-rows-workstreams");
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["table"][&ws[0].id]["state"] == "Needs you"
        });
        shell.save(&out, "round2-item4-table-needs-ok-dark");
        let mut stopped_cap = sample_main_line(&project, &ws, now);
        stopped_cap.state = MergeLineState::Stopped {
            stop: MergeStop::TargetFails,
            detail: "test failed".to_string(),
            since: now - 60_000.0,
            approval: None,
        };
        stopped_cap.groups.clear();
        stopped_cap.in_line[0].state =
            hyprlayer_core::models::MergeEntryState::Waiting { place: 1 };
        stopped_cap.in_line[1].state =
            hyprlayer_core::models::MergeEntryState::Waiting { place: 2 };
        shell.set_state(Some(make_state(stopped_cap)));
        shell.click("board-view-triage");
        shell.wait(SETTLE, |d| d["shell"]["board"]["view"] == "triage");
        shell.save(&out, "round2-item4-triage-stopped-dark");
        shell.click("board-view-board");
        shell.wait(SETTLE, |d| painted(d, &card0));

        let mut stack_conf_cap = sample_main_line(&project, &ws, now);
        stack_conf_cap.groups.clear();
        stack_conf_cap.in_line = vec![super::entry(
            &ws[1],
            hyprlayer_core::models::MergeEntryState::Conflict {
                with: Some(hyprlayer_core::models::MergeParty {
                    pr_number: ws[0].pr,
                    workstream_id: Some(ws[0].id.clone()),
                    title: ws[0].title.clone(),
                }),
                files: vec!["src/checkout/session.ts".to_string()],
                since: now - 60_000.0,
            },
            None,
            false,
            vec![],
            None,
        )];
        stack_conf_cap.out.clear();
        let mut draft_state = make_state(stack_conf_cap);
        draft_state.previews.insert(
            ws[5].id.clone(),
            MergeJoinPreview {
                target: "main".to_string(),
                method: MergeMethod::Squash,
                places: MergePlaces::default(),
                refusal: Some(MergeRefusal::Draft),
            },
        );
        shell.set_state(Some(draft_state));
        shell.click(&format!("card-merge-detail:{}", ws[1].id));
        shell.wait(SETTLE, |d| painted(d, "merge-detail"));
        shell.save(&out, "round2-item7-stack-conflict-panel-dark");
        shell.key("escape");
        shell.wait(SETTLE, |d| !painted(d, "merge-detail"));
        shell.right_click(&format!("card:{}", ws[5].id));
        shell.wait(SETTLE, |d| painted(d, "menu:merge-join-disabled"));
        shell.save(&out, "round2-item9-draft-menu-dark");
        shell.key("escape");
        shell.wait(SETTLE, |d| !painted(d, "menu:merge-join-disabled"));

        shell.set_state(None);
        open_pr(&gh.state, "gift-cards", not_yet_pr(418, "main"));
        io.handle()
            .block_on(client.attach_workstream_pr(ws[6].id.clone(), 418))
            .expect("attach pending pr for capture");
        shell.click(&format!("workstreams:{}", ws[6].id));
        shell.wait(SETTLE, |d| {
            painted(d, "changes-pr-merge") && painted(d, "changes-pr-github-checks")
        });
        shell.save(&out, "round2-item2-pending-panel-dark");
        let merge_b = shell.bounds("changes-pr-merge");
        let merge_p = point(
            merge_b.origin.x + merge_b.size.width * 0.5,
            merge_b.origin.y + merge_b.size.height * 0.5,
        );
        shell.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
            position: merge_p,
            pressed_button: None,
            modifiers: Modifiers::default(),
        })]);
        shell.cx.advance_clock(Duration::from_secs(2));
        shell.save(&out, "round2-item3-closed-tooltip-dark");
        shell.click("changes-pr-merge");
        shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
        shell.dispatch([PlatformInput::MouseMove(MouseMoveEvent {
            position: merge_p,
            pressed_button: None,
            modifiers: Modifiers::default(),
        })]);
        shell.cx.advance_clock(Duration::from_secs(2));
        shell.save(&out, "round2-item3-menu-no-tooltip-dark");
        shell.key("escape");

        let nav = shell
            .cx
            .read_entity(&shell.desktop, |d, _| d.navigation.clone());
        let p_disc = project.clone();
        let _ = shell.cx.update_window(shell.window.into(), |_, _, cx| {
            nav.update(cx, |n, cx| {
                n.changes = None;
                n.go(Route::project(&p_disc), cx);
            });
        });
        shell.cx.run_until_parked();
        shell.wait(SETTLE, |d| painted(d, &card0));
        let mut disc_line = sample_needs_ok_line(&project, &ws, now);
        disc_line.out.push(super::entry(
            &ws[5],
            hyprlayer_core::models::MergeEntryState::Failed {
                check: "cargo test".to_string(),
                output_tail: "test failed".to_string(),
                since: now - 120_000.0,
            },
            None,
            false,
            vec![],
            None,
        ));
        shell.set_state(Some(make_state(disc_line)));
        shell.proxy.cut(true);
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["connected"] == false
        });
        shell.save(&out, "round2-item10-disconnected-dark");
        shell.proxy.cut(false);
        shell.wait(SETTLE, |d| {
            d["shell"]["board"]["mergeLine"]["connected"] == true
        });

        let mut fail_drop_line = sample_main_line(&project, &ws, now);
        fail_drop_line.in_line.truncate(3);
        fail_drop_line.in_line[2].places = MergePlaces {
            next: true,
            after: vec![],
        };
        let gift_conflict = super::entry(
            &ws[6],
            hyprlayer_core::models::MergeEntryState::Conflict {
                with: Some(hyprlayer_core::models::MergeParty {
                    pr_number: ws[1].pr,
                    workstream_id: Some(ws[1].id.clone()),
                    title: ws[1].title.clone(),
                }),
                files: vec![
                    "src/checkout/cart.ts".to_string(),
                    "src/checkout/tax.ts".to_string(),
                ],
                since: now - 2.0 * 60_000.0,
            },
            None,
            false,
            vec![],
            None,
        );
        fail_drop_line.out = vec![gift_conflict.clone()];
        let mut fail_drop_state = make_state(fail_drop_line);
        fail_drop_state.previews.insert(
            ws[3].id.clone(),
            MergeJoinPreview {
                target: "main".to_string(),
                method: MergeMethod::Squash,
                places: MergePlaces {
                    next: true,
                    after: vec![ws[2].id.clone()],
                },
                refusal: None,
            },
        );
        fail_drop_state.previews.insert(
            ws[6].id.clone(),
            MergeJoinPreview {
                target: "main".to_string(),
                method: MergeMethod::Squash,
                places: MergePlaces {
                    next: true,
                    after: vec![ws[2].id.clone()],
                },
                refusal: None,
            },
        );
        shell.set_state(Some(fail_drop_state));
        let ord_b = shell.bounds(&format!("card:{}", ws[3].id));
        let gift_b = shell.bounds(&format!("card:{}", ws[6].id));
        let from_ord = point(
            ord_b.origin.x + ord_b.size.width * 0.5,
            ord_b.origin.y + ord_b.size.height * 0.5,
        );
        let over_gift = point(
            gift_b.origin.x + gift_b.size.width * 0.5,
            gift_b.bottom() - px(8.0),
        );
        let mid_ord = point(
            (from_ord.x + over_gift.x) * 0.5,
            (from_ord.y + over_gift.y) * 0.5,
        );
        shell.dispatch([
            PlatformInput::MouseMove(MouseMoveEvent {
                position: from_ord,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: from_ord,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: mid_ord,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: over_gift,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
        ]);
        shell.wait(SETTLE, |d| {
            painted(d, "merge-drag-gap") && painted(d, "merge-drag-number:4")
        });
        shell.save_pair(&out, "failed-drop-hover");
        shell.key("escape");
        shell.dispatch([PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: over_gift,
            modifiers: Modifiers::default(),
            click_count: 1,
        })]);

        let mut rejoined_line = sample_main_line(&project, &ws, now);
        rejoined_line.in_line.truncate(3);
        let mut gift_rejoined = super::entry(
            &ws[6],
            hyprlayer_core::models::MergeEntryState::Waiting { place: 4 },
            None,
            true,
            vec![ws[2].id.as_str()],
            None,
        );
        gift_rejoined.last_failure = Some(gift_conflict.state);
        rejoined_line.in_line.push(gift_rejoined);
        rejoined_line.out.clear();
        shell.set_state(Some(make_state(rejoined_line)));
        shell.wait(SETTLE, |d| {
            painted(d, &format!("merge-number:{}:4", ws[6].id))
                && painted(d, &format!("card-merge-detail:{}", ws[6].id))
        });
        shell.save_pair(&out, "rejoined-conflict-card");
        shell.click(&format!("card-merge-detail:{}", ws[6].id));
        shell.wait(SETTLE, |d| painted(d, "merge-detail"));
        shell.save(&out, "rejoined-conflict-popover-dark");
        shell.key("escape");

        eprintln!("saved merge-line captures to {}", out.display());
    }
}
