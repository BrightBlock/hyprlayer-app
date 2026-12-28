use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, point, px,
};
use hyprlayer_core::models::{
    MergeApproval, MergeBlock, MergeEntry, MergeEntryState, MergeGroup, MergeJoinPreview,
    MergeLine, MergeLineState, MergeMethod, MergeParty, MergePlaces, MergeStop,
};
use hyprlayer_desktop::error::UiError;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_desktop::state::merge_line::TestMergeState;
use hyprlayer_e2e::desktop::{Shell, page, painted, sidebar_line};
use hyprlayer_e2e::fake_gh::{self, FakePr, set_pr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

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

fn attach_pr(
    j: &mut Journey,
    io: &Io,
    client: &RpcClient,
    gh: &Path,
    ws: &str,
    branch: &str,
    number: u32,
) {
    let pr = FakePr {
        merge_state: "CLEAN",
        review_decision: "APPROVED",
        checks: vec![json!({
            "__typename": "CheckRun",
            "name": "ci",
            "status": "COMPLETED",
            "conclusion": "SUCCESS",
            "startedAt": "2026-01-01T00:00:00Z",
            "checkSuite": { "workflowRun": { "event": "pull_request", "workflow": { "name": "ci" } } },
        })],
        head: None,
        ..FakePr::new(number, "OPEN")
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

struct Ws {
    id: String,
    title: String,
    pr: u32,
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
        pr_url: format!("https://github.com/acme/storefront/pull/{}", ws.pr),
        method: MergeMethod::Squash,
        state,
        group_id: group_id.map(str::to_string),
        stacked_on: None,
        places: MergePlaces {
            next,
            after: after.into_iter().map(str::to_string).collect(),
        },
        agent_fixing_since: fixing_since,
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
            entry(&ws[0], MergeEntryState::Checking { since: six_m }, Some("g1"), false, vec![], None),
            entry(&ws[1], MergeEntryState::Checking { since: six_m }, Some("g1"), false, vec![], None),
            entry(
                &ws[2],
                MergeEntryState::Waiting { place: 1 },
                None,
                true,
                vec![&ws[3].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[3],
                MergeEntryState::Waiting { place: 2 },
                None,
                true,
                vec![&ws[2].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[4],
                MergeEntryState::Waiting { place: 3 },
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
            entry(&ws[0], MergeEntryState::NeedsOk { since: two_m }, Some("g-ok"), false, vec![], None),
            entry(&ws[1], MergeEntryState::NeedsOk { since: two_m }, Some("g-ok"), false, vec![], None),
            entry(
                &ws[2],
                MergeEntryState::Waiting { place: 1 },
                None,
                true,
                vec![&ws[3].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[3],
                MergeEntryState::Waiting { place: 2 },
                None,
                true,
                vec![&ws[2].id, &ws[4].id],
                None,
            ),
            entry(
                &ws[4],
                MergeEntryState::Waiting { place: 3 },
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
            entry(&ws[0], MergeEntryState::Waiting { place: 1 }, None, true, vec![], None),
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
    let _ = shell.cx.update_window(shell.window.into(), |_, window, cx| {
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
    point(b.origin.x + b.size.width * 0.5, b.origin.y + b.size.height * 0.5)
}

#[test]
fn gpui_merge_line() {
    let io = Io::start();
    #[cfg(feature = "render-capture")]
    if std::env::var("HYPRLAYER_CAPTURE_MERGE_LINE").is_ok() {
        capture::run(&io);
        return;
    }
    let sandbox = Sandbox::new();
    let gh = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    let mut j = Journey::new("gpui_merge_line", &sandbox);
    let repo = sandbox.fixture_repo("storefront", &[("README.md", "# storefront\n")]);
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

    let specs = [
        ("Cart totals rounding", 412),
        ("Saved addresses", 415),
        ("Guest checkout", 420),
        ("Order history page", 417),
        ("Search filters", 409),
        ("Checkout retries", 421),
        ("Gift cards", 418),
    ];
    let mut ws = Vec::new();
    for (i, (title, pr)) in specs.iter().enumerate() {
        let created = io
            .handle()
            .block_on(create_workstream(&mut j, &client, &project, title));
        let id = text(&created, "/item/id");
        let branch = text(&created, "/item/branch");
        j.alias(&id, &format!("$WS_{i}"));
        attach_pr(&mut j, &io, &client, &gh, &id, &branch, *pr);
        ws.push(Ws {
            id,
            title: (*title).to_string(),
            pr: *pr,
        });
    }

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 900.0);
    let project_tile = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_tile));
    shell.click(&project_tile);
    let card0 = format!("card:{}", ws[0].id);
    shell.wait(SETTLE, |d| painted(d, &card0));

    j.step("with merge_line off, the board, menu, sidebar filter and settings stay unchanged");
    let off_dump = shell.dump();
    shell.right_click(&format!("card:{}", ws[3].id));
    let (_, menu_off) = shell.wait(SETTLE, |d| painted(d, "menu:change-pr"));
    shell.key("escape");
    shell.click("projects-filter");
    let (_, filter_off) = shell.wait(SETTLE, |d| painted(d, "menu:filter:working"));
    shell.key("escape");
    j.guard(
        "merge_line is off and exposes no merge menu items or MERGE filter",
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

    j.step("with merge_line on, Review sorts in merge order with out and non-line cards below, and sidebar shows chips");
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
    let d = shell.dump();
    let review = column(&d, "review");
    let expected_review: Vec<String> = ws.iter().map(|w| w.id.clone()).collect();
    let has_checking_chip = painted(&d, &format!("sidebar-chip:{}:CHECKING", ws[0].id));
    let has_merge1_chip = painted(&d, &format!("sidebar-chip:{}:MERGE 1", ws[2].id));
    let has_merge2_chip = painted(&d, &format!("sidebar-chip:{}:MERGE 2", ws[3].id));
    let has_fixing_working = painted(&d, &format!("sidebar-chip:{}:WORKING", ws[5].id));
    j.guard(
        "Review matches exact merge order and sidebar shows CHECKING, MERGE n, and WORKING for fixing",
        review == expected_review
            && has_checking_chip
            && has_merge1_chip
            && has_merge2_chip
            && has_fixing_working,
        json!({
            "review": review,
            "checking": has_checking_chip,
            "merge1": has_merge1_chip,
            "merge2": has_merge2_chip,
            "fixingWorking": has_fixing_working,
        }),
    );

    j.step("sidebar MERGE filter shows only merge-line rows and keeps them out of reorder");
    shell.click("projects-filter");
    let (has_merge_entry, _) = shell.wait(SETTLE, |d| painted(d, "menu:filter:merge"));
    shell.click("menu:filter:merge");
    let (bar_shown, d_filt) = shell.wait(SETTLE, |d| painted(d, "projects-filter-bar"));
    let kept_in_line = painted(&d_filt, &format!("workstreams:{}", ws[2].id));
    let hid_non_line = !painted(&d_filt, &format!("workstreams:{}", ws[6].id));
    let hid_fixing = !painted(&d_filt, &format!("workstreams:{}", ws[5].id));
    shell.click("projects-filter-clear");
    shell.wait(SETTLE, |d| !painted(d, "projects-filter-bar"));
    j.guard(
        "MERGE filter keeps waiting/checking rows and excludes non-line and fixing rows",
        has_merge_entry && bar_shown && kept_in_line && hid_non_line && hid_fixing,
        json!({
            "hasEntry": has_merge_entry,
            "keptInLine": kept_in_line,
            "hidNonLine": hid_non_line,
            "hidFixing": hid_fixing,
        }),
    );

    j.step("right-click offers the server-allowed merge items for waiting, checking, and non-line cards");
    shell.right_click(&format!("card:{}", ws[0].id));
    let (chk_menu, d_chk) = shell.wait(SETTLE, |d| painted(d, "menu:merge-take-out"));
    let chk_only_take_out =
        chk_menu && !painted(&d_chk, "menu:merge-next") && !painted(&d_chk, "menu:merge-join");
    shell.key("escape");
    shell.right_click(&format!("card:{}", ws[6].id));
    let (new_menu, d_new) = shell.wait(SETTLE, |d| painted(d, "menu:merge-join"));
    let new_has_next = painted(&d_new, "menu:merge-next") && !painted(&d_new, "menu:merge-take-out");
    shell.key("escape");
    shell.right_click(&format!("card:{}", ws[3].id));
    let (wait_menu, _) = shell.wait(SETTLE, |d| painted(d, "menu:merge-next"));
    shell.click("menu:merge-next");
    let (moved_menu, d_after_menu) = shell.wait(SETTLE, |d| {
        column(d, "review").get(2).map(String::as_str) == Some(ws[3].id.as_str())
    });
    j.guard(
        "checking shows only Take out of line, non-line shows Merge/Merge next, and Merge next moves card",
        chk_only_take_out && new_menu && new_has_next && wait_menu && moved_menu,
        json!({
            "chkOnlyTakeOut": chk_only_take_out,
            "newMenu": new_menu && new_has_next,
            "movedOrder": column(&d_after_menu, "review"),
        }),
    );

    j.step("dragging in Review respects checking lock, stacked-PR refusal, Escape cancel, reorder, join, and server refusal");
    let plain_click_id = format!("card:{}", ws[6].id);
    shell.click(&plain_click_id);
    let (opened_ws, _) = shell.wait(SETTLE, |d| page(d) == "workstream");
    shell.nav(|n, _, cx| n.go(Route::project(&project), cx));
    shell.wait(SETTLE, |d| page(d) == "board" && painted(d, &card0));

    let c0_pt = center_of(&mut shell, &format!("card:{}", ws[0].id));
    let c3_pt = center_of(&mut shell, &format!("card:{}", ws[3].id));
    begin_drag(&mut shell, c0_pt, c3_pt);
    let chk_drag_ignored = shell.dump()["shell"]["board"]["mergeLine"]["dragging"].is_null();
    release_drag(&mut shell, c3_pt);

    let stacked_pt = center_of(&mut shell, &format!("card:{}", ws[4].id));
    let top_wait_b = shell
        .bounds_of(&format!("card:{}", ws[3].id))
        .expect("ws3 bounds");
    let above_wait = point(
        top_wait_b.origin.x + top_wait_b.size.width * 0.5,
        top_wait_b.origin.y + px(8.0),
    );
    begin_drag(&mut shell, stacked_pt, above_wait);
    let impossible_refused = shell.dump()["shell"]["board"]["mergeLine"]["hoveredSlot"].is_null();
    release_drag(&mut shell, above_wait);

    let ws2_pt = center_of(&mut shell, &format!("card:{}", ws[2].id));
    begin_drag(&mut shell, ws2_pt, above_wait);
    let d_mid = shell.dump();
    let mid_drag_ok = d_mid["shell"]["board"]["mergeLine"]["dragging"] == json!(ws[2].id)
        && painted(&d_mid, "merge-drag-gap")
        && painted(&d_mid, "merge-drag-lifted");
    shell.key("escape");
    shell.next_frames(2);
    let d_esc = shell.dump();
    let esc_cancelled = d_esc["shell"]["board"]["mergeLine"]["dragging"].is_null()
        && column(&d_esc, "review").get(2).map(String::as_str) == Some(ws[3].id.as_str());
    release_drag(&mut shell, above_wait);

    let ws2_pt = center_of(&mut shell, &format!("card:{}", ws[2].id));
    begin_drag(&mut shell, ws2_pt, above_wait);
    release_drag(&mut shell, above_wait);
    let (drag_moved, _) = shell.wait(SETTLE, |d| {
        column(d, "review").get(2).map(String::as_str) == Some(ws[2].id.as_str())
    });

    let ws6_pt = center_of(&mut shell, &format!("card:{}", ws[6].id));
    let ws3_b = shell
        .bounds_of(&format!("card:{}", ws[3].id))
        .expect("ws3 bounds");
    let after_ws3 = point(
        ws3_b.origin.x + ws3_b.size.width * 0.5,
        ws3_b.origin.y + ws3_b.size.height - px(4.0),
    );
    begin_drag(&mut shell, ws6_pt, after_ws3);
    release_drag(&mut shell, after_ws3);
    let (drag_joined, d_joined) = shell.wait(SETTLE, |d| {
        d["shell"]["board"]["mergeLine"]["inLine"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v == &json!(ws[6].id)))
    });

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
    let order_before_refusal = column(&d_joined, "review");
    let ws3_pt = center_of(&mut shell, &format!("card:{}", ws[3].id));
    let ws2_b = shell
        .bounds_of(&format!("card:{}", ws[2].id))
        .expect("ws2 bounds");
    let above_ws2 = point(
        ws2_b.origin.x + ws2_b.size.width * 0.5,
        ws2_b.origin.y + px(8.0),
    );
    begin_drag(&mut shell, ws3_pt, above_ws2);
    release_drag(&mut shell, above_ws2);
    let (refused_toast, d_refused) = shell.wait(SETTLE, |d| {
        !d["shell"]["toast"].is_null() && column(d, "review") == order_before_refusal
    });
    j.guard(
        "plain click opens workstream, checking/stacked drags refused, Escape cancels, drop moves/joins, server error reverts and toasts",
        opened_ws
            && chk_drag_ignored
            && impossible_refused
            && mid_drag_ok
            && esc_cancelled
            && drag_moved
            && drag_joined
            && refused_toast,
        json!({
            "openedWs": opened_ws,
            "chkDragIgnored": chk_drag_ignored,
            "impossibleRefused": impossible_refused,
            "midDragOk": mid_drag_ok,
            "escCancelled": esc_cancelled,
            "dragMoved": drag_moved,
            "dragJoined": drag_joined,
            "refusedToast": refused_toast,
            "toast": d_refused["shell"]["toast"],
        }),
    );

    j.step("NeedsOk cards move to Waiting with one Merge both button and feed the sidebar NEEDS YOU Merge ask");
    let needs_ok_line = sample_needs_ok_line(&project, &ws, now);
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![needs_ok_line])]),
            previews: previews.clone(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let d_ok = shell.dump();
    let waiting_cols = column(&d_ok, "waiting");
    let one_button = painted(&d_ok, &format!("card-merge-ok:{}", ws[0].id))
        && !painted(&d_ok, &format!("card-merge-ok:{}", ws[1].id));
    let sidebar_asks_merge = sidebar_line(&d_ok, &ws[0].id).as_deref() == Some("Merge")
        && sidebar_line(&d_ok, &ws[1].id).as_deref() == Some("Merge");
    shell.click(&format!("card-merge-ok:{}", ws[0].id));
    let (approved, d_merging) = shell.wait(SETTLE, |d| {
        column(d, "waiting").is_empty()
            && painted(d, &format!("sidebar-chip:{}:MERGING", ws[0].id))
    });
    j.guard(
        "both NeedsOk cards sit in Waiting with one Merge both button, sidebar shows NEEDS YOU Merge, and clicking approves",
        waiting_cols == vec![ws[0].id.clone(), ws[1].id.clone()]
            && one_button
            && sidebar_asks_merge
            && approved,
        json!({
            "waiting": waiting_cols,
            "oneButton": one_button,
            "sidebarAsksMerge": sidebar_asks_merge,
            "approved": approved,
            "reviewAfter": column(&d_merging, "review"),
        }),
    );

    j.step("held and stopped lines show their reason on the first card, and Resume restarts a stopped line");
    let stopped_line = sample_unshown_states_line(
        &project,
        &ws,
        MergeLineState::Stopped {
            stop: MergeStop::TargetChanged,
            detail: String::new(),
            since: now - 60_000.0,
        },
        now,
    );
    seed_merge_state(
        &mut shell,
        Some(TestMergeState {
            enabled: true,
            lines: HashMap::from([(project.clone(), vec![stopped_line])]),
            previews: previews.clone(),
            methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
            refuse_next: None,
            actions: Vec::new(),
        }),
    );
    let d_stopped = shell.dump();
    let resume_btn = format!("card-merge-resume:{}", ws[0].id);
    let conflict_failed_chip = painted(&d_stopped, &format!("sidebar-chip:{}:FAILED", ws[3].id));
    let has_resume = painted(&d_stopped, &resume_btn);
    shell.click(&resume_btn);
    let (resumed, _) = shell.wait(SETTLE, |d| !painted(d, &resume_btn));
    j.guard(
        "stopped line shows Resume on first card, unfixed conflict shows FAILED chip, and Resume clears it",
        has_resume && conflict_failed_chip && resumed,
        json!({
            "hasResume": has_resume,
            "conflictFailed": conflict_failed_chip,
            "resumed": resumed,
        }),
    );

    j.step("workstream page Merge button joins the line and then shows place pill with Merge next and Take out of line");
    let ws6_row = format!("workstreams:{}", ws[6].id);
    shell.click(&ws6_row);
    let (pr_ready, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge"));
    shell.click("changes-pr-merge");
    let (squash_shown, _) = shell.wait(SETTLE, |d| painted(d, "changes-pr-merge:squash"));
    shell.click("changes-pr-merge:squash");
    let (joined_ws, d_in_line) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["merge"]["inLine"].is_string()
    });
    shell.click("changes-pr-merge");
    let (in_line_menu, _) = shell.wait(SETTLE, |d| {
        painted(d, "changes-pr-merge:next") && painted(d, "changes-pr-merge:take-out")
    });
    shell.click("changes-pr-merge:take-out");
    let (taken_out, _) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["pr"]["merge"]["inLine"].is_null()
    });
    j.guard(
        "workstream Merge joins the line, switches to place pill with Merge next / Take out of line, and takes out",
        pr_ready && squash_shown && joined_ws && in_line_menu && taken_out,
        json!({
            "joinedLabel": d_in_line["shell"]["changes"]["pr"]["merge"]["inLine"],
            "inLineMenu": in_line_menu,
            "takenOut": taken_out,
        }),
    );

    j.step("project settings shows Check script beside existing scripts and Default merge method");
    let proj_for_settings = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&proj_for_settings, window, cx));
    let (settings_open, d_set) = shell.wait(SETTLE, |d| {
        painted(d, "psettings-script:check") && painted(d, "psettings-merge")
    });
    shell.click("psettings-merge:method:rebase");
    let (method_saved, _) = shell.wait(SETTLE, |d| {
        d["shell"]["projectSettings"]["mergeMethod"]["value"] == json!("rebase")
    });
    shell.key("escape");
    j.guard(
        "Check script and Default merge method appear and switching method saves",
        settings_open && method_saved,
        json!({
            "hasCheck": painted(&d_set, "psettings-script:check"),
            "hasMergeMethod": painted(&d_set, "psettings-merge"),
            "methodSaved": method_saved,
        }),
    );

    j.finish();
    shell.quit();
    let _ = Instant::now();
}

#[cfg(feature = "render-capture")]
mod capture {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use gpui::{
        AppContext as _, Entity, HeadlessAppContext, Modifiers, MouseButton, MouseDownEvent,
        MouseMoveEvent, MouseUpEvent, PlatformInput, Point, WindowHandle, point, px, size,
    };
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::models::{
        MergeHold, MergeJoinPreview, MergeLineState, MergeMethod, MergePlaces, MergeStop,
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
    use hyprlayer_e2e::fake_gh;
    use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{Journey, Sandbox, Server, Value, text};
    use hyprlayer_ui::track::Tracker;

    use super::{
        SETTLE, Ws, attach_pr, now_ms, sample_main_line, sample_needs_ok_line,
        sample_unshown_states_line,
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
        _proxy: Proxy,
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
                _proxy: proxy,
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

        fn set_state(&mut self, state: TestMergeState) {
            let nav = self
                .cx
                .read_entity(&self.desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.services
                    .merge_lines
                    .update(cx, |ml, cx| ml.set_test_state(Some(state), cx));
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn save(&mut self, out: &Path, name: &str) {
            self.cx.advance_clock(Duration::from_millis(200));
            self.dump();
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            save_png(&image, &out.join(format!("{name}.png")));
        }

        fn save_pair(&mut self, out: &Path, stem: &str) {
            self.set_theme(ThemeMode::Dark);
            self.save(out, &format!("{stem}-dark"));
            self.set_theme(ThemeMode::Light);
            self.save(out, &format!("{stem}-light"));
            self.set_theme(ThemeMode::Dark);
        }
    }

    pub fn run(io: &Io) {
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/e2e/merge-line-pics");
        let sandbox = Sandbox::new();
        let gh = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
        let mut j = Journey::new("gpui_merge_line_capture", &sandbox);
        let repo = sandbox.fixture_repo("storefront", &[("README.md", "# storefront\n")]);
        sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();
        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

        let specs = [
            ("Cart totals rounding", 412),
            ("Saved addresses", 415),
            ("Guest checkout", 420),
            ("Order history page", 417),
            ("Search filters", 409),
            ("Checkout retries", 421),
            ("Gift cards", 418),
        ];
        let mut ws = Vec::new();
        for (title, pr) in specs {
            let created = io
                .handle()
                .block_on(create_workstream(&mut j, &client, &project, title));
            let id = text(&created, "/item/id");
            let branch = text(&created, "/item/branch");
            attach_pr(&mut j, io, &client, &gh, &id, &branch, pr);
            ws.push(Ws {
                id,
                title: title.to_string(),
                pr,
            });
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

        shell.set_state(make_state(sample_main_line(&project, &ws, now)));
        shell.save_pair(&out, "board-main");

        shell.right_click(&format!("card:{}", ws[3].id));
        shell.wait(SETTLE, |d| painted(d, "menu:merge-next"));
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

        shell.set_state(make_state(sample_needs_ok_line(&project, &ws, now)));
        shell.wait(SETTLE, |d| painted(d, &format!("card-merge-ok:{}", ws[0].id)));
        shell.save_pair(&out, "board-needs-ok");

        shell.set_state(make_state(sample_unshown_states_line(
            &project,
            &ws,
            MergeLineState::Held {
                hold: MergeHold::RateLimited,
                detail: String::new(),
                retry_at: None,
            },
            now,
        )));
        shell.save_pair(&out, "board-held-and-states");

        shell.set_state(make_state(sample_unshown_states_line(
            &project,
            &ws,
            MergeLineState::Stopped {
                stop: MergeStop::TargetChanged,
                detail: String::new(),
                since: now - 60_000.0,
            },
            now,
        )));
        shell.save_pair(&out, "board-stopped");

        shell.set_state(make_state(sample_main_line(&project, &ws, now)));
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
            painted(d, "psettings-script:check") && painted(d, "psettings-merge")
        });
        shell.save_pair(&out, "project-settings");
        shell.key("escape");

        eprintln!("saved merge-line captures to {}", out.display());
    }
}
