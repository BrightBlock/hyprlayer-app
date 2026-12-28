use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use gpui::EntityInputHandler as _;
use gpui_component::WindowExt as _;
use gpui_component::input::AnyInputState;
use hyprlayer_core::models::review::{ReviewCommentState, ReviewSide, ReviewVerdict};
use hyprlayer_core::runtime::reviews::{ReviewComment, ReviewView};
use hyprlayer_core::settings::{AppSettings, CustomPrompt};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::keymap;
use hyprlayer_e2e::desktop::{Shell, mac, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);
const README: &str = "README.md";
const CALC: &str = "a/calc.rs";
const BIG: &str = "big/lines.txt";
const EVERY_LETTER: &str = "crexdvnpsmgto?/[] CREXDVNPSMGTO";
const PLAN: &str = "# Calc plan\n\n## Phase 1: Calc\n\n- [ ] Join the sums\n";

fn plan_script() -> String {
    [
        ("toolu-plan", "ExitPlanMode", json!({ "plan": PLAN })),
        (
            "toolu-todo",
            "TodoWrite",
            json!({ "todos": [{ "content": "Join the sums", "status": "in_progress", "activeForm": "Joining" }] }),
        ),
        (
            "toolu-edit",
            "Edit",
            json!({ "file_path": CALC, "old_string": "", "new_string": "1" }),
        ),
    ]
    .into_iter()
    .flat_map(|(id, name, input)| {
        [
            json!({ "type": "assistant", "session_id": "{sid}", "message": { "role": "assistant", "content": [
                { "type": "tool_use", "id": id, "name": name, "input": input },
            ]}}),
            json!({ "type": "user", "session_id": "{sid}", "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": id, "content": "ok" },
            ]}}),
        ]
    })
    .map(|line| format!("{line}\n"))
    .collect()
}

fn calc(edited: bool) -> String {
    (1..=60)
        .filter_map(|n| match (edited, n) {
            (true, 10) => Some("let joined = 33;\n".to_string()),
            (true, 11 | 12) => None,
            (true, 40) => Some("let v40 = 400;\n".to_string()),
            _ => Some(format!("let v{n} = {n};\n")),
        })
        .collect()
}

fn big(edited: bool) -> String {
    let word = if edited { "new" } else { "old" };
    (0..6000)
        .map(|n| match n % 3 {
            0 => format!("kept line {n}\n"),
            _ => format!("{word} line {n} with enough text to look like a line of code\n"),
        })
        .collect()
}

fn small(ix: usize, edited: bool) -> String {
    let body = if edited {
        format!("{}", ix + 1)
    } else {
        "0".into()
    };
    format!("pub fn f{ix}() -> usize {{\n    {body}\n}}\n")
}

fn files(edited: bool) -> Vec<(String, String)> {
    [
        (README.to_string(), format!("# demo {edited}\n")),
        (CALC.to_string(), calc(edited)),
        ("a/logo.bin".to_string(), format!("\0{edited}")),
        (BIG.to_string(), big(edited)),
    ]
    .into_iter()
    .chain((0..120).map(|ix| (format!("m/file_{ix:03}.rs"), small(ix, edited))))
    .collect()
}

fn review(d: &Value) -> &Value {
    &d["shell"]["review"]
}

fn keyboard(d: &Value) -> &Value {
    &review(d)["keyboard"]
}

fn line(d: &Value) -> &Value {
    &review(d)["pane"]["diff"]["cursor"]["at"]
}

fn composer<'a>(d: &'a Value, key: &str) -> Option<&'a Value> {
    review(d)["composers"]
        .as_array()?
        .iter()
        .find(|c| c["key"] == key)
}

fn shows(d: &Value, path: &str) -> bool {
    review(d)["selected"] == path
        && review(d)["pane"]["path"] == path
        && review(d)["pane"]["sides"] == "shown"
        && review(d)["pane"]["diff"]["painted"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
}

fn press(shell: &mut Shell, chord: &str) {
    shell.press_key(&keymap::keystroke(chord, mac()));
}

fn presses(shell: &mut Shell, chords: &[&str]) -> Value {
    chords.iter().for_each(|c| press(shell, c));
    shell.dump()
}

fn read(io: &Io, client: &RpcClient, ws: &str) -> ReviewView {
    io.handle()
        .block_on(client.get_review(ws.to_string()))
        .expect("get_review")
}

fn by_body(review: &ReviewView, body: &str) -> Option<ReviewComment> {
    let mut found = review.comments.iter().filter(|c| c.body == body);
    found.next().cloned().filter(|_| found.next().is_none())
}

fn held(shell: &mut Shell, chord: &str, times: usize) -> Value {
    let key = keymap::keystroke(chord, mac());
    let mut took: Vec<f64> = (0..times)
        .map(|_| {
            let at = Instant::now();
            shell.key_held(&key);
            let took = at.elapsed().as_secs_f64() * 1000.;
            shell.advance_clock(Duration::from_millis(33));
            took
        })
        .collect();
    took.sort_by(f64::total_cmp);
    let at = |q: f64| (took[((took.len() - 1) as f64 * q) as usize] * 10.).round() / 10.;
    json!({ "keys": times, "p50": at(0.5), "p95": at(0.95), "max": at(1.) })
}

fn hold(shell: &mut Shell, chord: &str) {
    let key = keymap::keystroke(chord, mac());
    shell.key(&key);
    (0..30).for_each(|_| {
        shell.advance_clock(Duration::from_millis(33));
        shell.key_held(&key);
    });
    shell.release(&key);
}

fn text_of(d: &Value, key: &str) -> Value {
    composer(d, key).map_or(Value::Null, |c| c["text"].clone())
}

fn ships(shell: &mut Shell, io: &Io, client: &RpcClient, ws: &str) -> usize {
    let count = || {
        io.handle()
            .block_on(client.list_sessions(ws.to_string()))
            .expect("list_sessions")
            .iter()
            .filter(|s| s.stage == Stage::Ship)
            .count()
    };
    shell.wait(Duration::from_secs(2), |_| count() > 0);
    count()
}

fn composing(shell: &mut Shell, text: &str) -> bool {
    let text = text.to_string();
    shell.nav(move |_, window, cx| {
        let input = window.focused_input(cx);
        match input {
            Some(AnyInputState::Input(s)) => s.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, &text, None, window, cx);
                s.is_composing()
            }),
            Some(AnyInputState::Textarea(s)) => s.update(cx, |s, cx| {
                s.replace_and_mark_text_in_range(None, &text, None, window, cx);
                s.is_composing()
            }),
            _ => false,
        }
    })
}

fn commit(shell: &mut Shell, text: &str) {
    let text = text.to_string();
    shell.nav(move |_, window, cx| match window.focused_input(cx) {
        Some(AnyInputState::Input(s)) => s.update(cx, |s, cx| {
            s.replace_text_in_range(None, &text, window, cx);
        }),
        Some(AnyInputState::Textarea(s)) => s.update(cx, |s, cx| {
            s.replace_text_in_range(None, &text, window, cx);
        }),
        _ => {}
    });
}

fn seed(j: &mut Journey, io: &Io, client: &RpcClient) {
    io.handle().block_on(async {
        let current = j
            .call(client, Request::GetAppSettings {})
            .await
            .expect("get_app_settings");
        let mut settings: AppSettings =
            serde_json::from_value(current).expect("decode the settings");
        let prompt = |id: &str, name: &str, chord: &str| CustomPrompt {
            id: id.into(),
            name: name.into(),
            body: format!("{name} now."),
            chord: Some(chord.into()),
            ..CustomPrompt::default()
        };
        settings.prompts.custom = vec![
            prompt("e2e-letter", "Letter", "c"),
            prompt("e2e-chord", "Chord", "mod+alt+j"),
        ];
        settings
            .keybindings
            .overrides
            .insert("review.layout".into(), Some("y".into()));
        j.call(client, Request::SetAppSettings { settings })
            .await
            .expect("set_app_settings");
    });
}

fn implement(j: &mut Journey, io: &Io, client: &RpcClient, sandbox: &Sandbox, ws: &str) -> bool {
    control(sandbox, "script", &plan_script());
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.to_string(),
            Stage::Implement,
            "Build the calc".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    j.alias(&session.id, "$IMPLEMENT");
    let session_id = session.id.clone();
    io.handle()
        .block_on(j.call(client, Request::LaunchAndConverse { session_id }))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    let deadline = Instant::now() + START;
    let idle = || {
        io.handle()
            .block_on(client.list_sessions(ws.to_string()))
            .unwrap_or_default()
            .iter()
            .any(|s| s.id == session.id && !s.working)
    };
    while !idle() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    io.handle()
        .block_on(client.kill_session(session.id.clone()))
        .is_ok()
}

fn write(worktree: &Path, files: &[(String, String)]) {
    for (rel, content) in files {
        let path = worktree.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the dir");
        std::fs::write(path, content).expect("write a worktree file");
    }
}

#[test]
fn gpui_review_keyboard() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_review_keyboard", &sandbox);
    let base = files(false);
    let base: Vec<(&str, &str)> = base.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let repo = sandbox.fixture_repo("demo", &base);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let created = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Keys only"));
    let ws = text(&created, "/item/id");
    let worktree = std::path::PathBuf::from(text(&created, "/item/worktreePath"));
    seed(&mut j, &io, &client);
    let built = implement(&mut j, &io, &client, &sandbox, &ws);
    std::fs::remove_file(worktree.join("counter.txt")).expect("remove the stub's file");
    write(&worktree, &files(true));

    let mut shell = Shell::open(&io, &sandbox);
    shell.wait(SETTLE, |d| {
        d["shell"]["dashboard"]["home"]["pins"][0]["id"] == json!(ws)
    });
    shell.nav(|n, _, cx| n.open_workstream(&ws, cx));
    shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(ws)
            && d["shell"]["tabs"]["panes"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
    });

    j.step("the chord opens the review, and the arrows walk its files");
    press(&mut shell, "mod+shift+r");
    let (opened, d) = shell.wait(SETTLE, |d| shows(d, README));
    assert!(opened, "no review to work in: {}", review(&d));
    let total = review(&d)["files"].as_array().map_or(0, Vec::len);
    press(&mut shell, "down");
    let (second, _) = shell.wait(SETTLE, |d| shows(d, CALC));
    let third = review(&presses(&mut shell, &["j"]))["selected"].clone();
    let last = review(&presses(&mut shell, &["end"]))["selected"].clone();
    let up = review(&presses(&mut shell, &["k", "up"]))["selected"].clone();
    let first = review(&presses(&mut shell, &["home"]))["selected"].clone();
    let paged = review(&presses(&mut shell, &["pagedown"]))["selected"].clone();
    let turned = paged.as_str().is_some_and(|p| p.starts_with("m/file_"));
    let back = review(&presses(&mut shell, &["pageup"]))["selected"].clone();
    j.guard(
        "Down, j, End, k, Up, Home, Page Down and Page Up each land on their file with no click",
        built
            && total == 124
            && second
            && third == "a/logo.bin"
            && last == "m/file_119.rs"
            && up == "m/file_117.rs"
            && first == README
            && turned
            && back == README,
        json!({ "files": total, "third": third, "last": last, "up": up, "first": first, "back": back }),
    );
    let walk = held(&mut shell, "down", 100);
    let (settled, d) = shell.wait(SETTLE, |d| shows(d, "m/file_096.rs"));
    let on_screen = painted(&d, "review-file:m/file_096.rs");
    j.note("held_down_124_files_ms", walk);
    j.guard(
        "a held Down moves one file per repeat, keeps the row on screen, and the diff it stops on loads",
        settled && on_screen,
        json!({ "selected": review(&d)["selected"], "painted": on_screen }),
    );

    j.step(
        "the filter takes every review letter as text, and the arrows go from it to its matches",
    );
    press(&mut shell, "home");
    press(&mut shell, "slash");
    shell.type_text(EVERY_LETTER);
    let typed = keyboard(&shell.dump())["filter"].clone();
    let calm = review(&shell.dump())["selected"].clone();
    press(&mut shell, "escape");
    let kept = keyboard(&shell.dump())["filter"].clone();
    press(&mut shell, "escape");
    let cleared = keyboard(&shell.dump())["filter"].clone();
    press(&mut shell, "mod+f");
    let marked = composing(&mut shell, "file_04");
    press(&mut shell, "enter");
    let held_by_ime = review(&shell.dump())["selected"].clone();
    commit(&mut shell, "file_04");
    let d = presses(&mut shell, &["down", "down"]);
    let matched = review(&d)["selected"].clone();
    let ended = review(&presses(&mut shell, &["end", "bracketright"]))["selected"].clone();
    press(&mut shell, "escape");
    j.guard(
        "the letters land in the filter and nothing else moves; Esc leaves it with its text, then clears it",
        typed == EVERY_LETTER && calm == README && kept == EVERY_LETTER && cleared == "",
        json!({ "typed": typed, "selected": calm, "kept": kept, "cleared": cleared }),
    );
    j.guard(
        "Enter while an input method composes picks nothing; Down then goes to the first match, and file keys stay in the matches",
        marked
            && held_by_ime == README
            && matched == "m/file_041.rs"
            && ended == "m/file_040.rs"
            && keyboard(&shell.dump())["filter"] == "",
        json!({ "selected": held_by_ime, "matched": matched, "wrapped": ended }),
    );

    j.step(
        "Enter goes into the diff at its first change; n, p and the arrows move by change and line",
    );
    presses(&mut shell, &["home", "down"]);
    shell.wait(SETTLE, |d| shows(d, CALC));
    let entered = presses(&mut shell, &["enter"]);
    let at = line(&entered).clone();
    let area = keyboard(&entered)["area"].clone();
    let next = line(&presses(&mut shell, &["n"])).clone();
    let prior = line(&presses(&mut shell, &["p"])).clone();
    let above = line(&presses(&mut shell, &["up"])).clone();
    let top = line(&presses(&mut shell, &["home"])).clone();
    let rows = review(&shell.dump())["pane"]["diff"]["rows"].as_u64();
    let opened = review(&presses(&mut shell, &["enter"]))["pane"]["diff"]["rows"].as_u64();
    j.guard(
        "the cursor starts on the first removed line, and each key lands where it says",
        area == "diff"
            && at == "o:10"
            && next == "o:40"
            && prior == "o:10"
            && above == "m:9"
            && top.as_str().is_some_and(|t| t.starts_with("collapsed:")),
        json!({ "area": area, "enter": at, "n": next, "p": prior, "up": above, "home": top }),
    );
    j.guard(
        "Enter on the hidden run shows its lines",
        opened > rows,
        json!({ "before": rows, "after": opened }),
    );

    j.step(
        "c comments on the line under the cursor, a removed one included, and Cmd/Ctrl+Enter sends",
    );
    presses(&mut shell, &["home", "n", "c"]);
    shell.type_text(EVERY_LETTER);
    let d = shell.dump();
    let written = composer(&d, "line:o:10").map(|c| c["text"].clone());
    let calm = review(&d)["selected"] == CALC && review(&d)["mode"] == "unified";
    let marked = composing(&mut shell, "に");
    press(&mut shell, "mod+enter");
    let waited = composer(&shell.dump(), "line:o:10").is_some_and(|c| c["sending"] == false);
    commit(&mut shell, "日");
    press(&mut shell, "mod+enter");
    let body = format!("{EVERY_LETTER}日");
    let (sent, d) = shell.wait(SETTLE, |d| {
        composer(d, "line:o:10").is_none() && review(d)["unsent"] == json!(1)
    });
    let removed = by_body(&read(&io, &client, &ws), &body);
    let id = removed.as_ref().map(|c| c.id.clone()).unwrap_or_default();
    j.alias(&id, "$COMMENT");
    j.guard(
        "the letters are only text, and the server holds one comment on the removed line",
        written == Some(json!(EVERY_LETTER))
            && calm
            && marked
            && waited
            && sent
            && removed
                .as_ref()
                .is_some_and(|c| c.path == CALC && c.side == ReviewSide::Original && c.line == 10),
        json!({ "written": written, "composing": marked, "line": removed.map(|c| c.line) }),
    );
    let after = line(&d).clone();
    let down = keyboard(&presses(&mut shell, &["down"]))["at"].clone();
    let below = line(&presses(&mut shell, &["down"])).clone();
    let returned = keyboard(&presses(&mut shell, &["up"]))["at"].clone();
    j.guard(
        "focus is back on the line, and the arrows stop on the comment between its line and the next",
        after == "o:10"
            && down == json!(format!("comment:{id}"))
            && below == "o:11"
            && returned == down,
        json!({ "after": after, "down": down, "below": below, "up": returned }),
    );

    j.step("r, e, x and d reply to, edit, resolve and delete the comment under the cursor");
    press(&mut shell, "r");
    shell.type_text("Fixed in review.");
    press(&mut shell, "mod+enter");
    let (replied, _) = shell.wait(SETTLE, |d| review(d)["unsent"] == json!(2));
    let reply = by_body(&read(&io, &client, &ws), "Fixed in review.");
    let reply_id = reply.as_ref().map(|c| c.id.clone()).unwrap_or_default();
    j.alias(&reply_id, "$REPLY");
    let on_reply = keyboard(&presses(&mut shell, &["down"]))["at"].clone();
    press(&mut shell, "e");
    shell.type_text(" Done.");
    press(&mut shell, "mod+enter");
    let (edited, _) = shell.wait(SETTLE, |_| {
        by_body(&read(&io, &client, &ws), "Fixed in review. Done.")
            .is_some_and(|c| c.id == reply_id)
    });
    shell.wait(SETTLE, |d| review(d)["composers"] == json!([]));
    j.guard(
        "the reply joins the thread, and its edit is saved",
        replied
            && reply.is_some_and(|c| c.parent_id.as_deref() == Some(id.as_str()))
            && on_reply == json!(format!("comment:{reply_id}"))
            && edited,
        json!({ "at": on_reply, "edited": edited }),
    );
    press(&mut shell, "d");
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "review-delete-confirm"));
    press(&mut shell, "escape");
    let (closed, d) = shell.wait(SETTLE, |d| !painted(d, "review-delete-confirm"));
    let stayed = keyboard(&d)["at"] == on_reply;
    press(&mut shell, "d");
    shell.wait(SETTLE, |d| painted(d, "review-delete-confirm"));
    presses(&mut shell, &["left", "enter"]);
    shell.wait(SETTLE, |d| !painted(d, "review-delete-confirm"));
    let cancelled = by_body(&read(&io, &client, &ws), "Fixed in review. Done.").is_some();
    press(&mut shell, "d");
    shell.wait(SETTLE, |d| painted(d, "review-delete-confirm"));
    press(&mut shell, "enter");
    let (deleted, d) = shell.wait(SETTLE, |d| {
        review(d)["unsent"] == json!(1) && keyboard(d)["at"] == json!(format!("comment:{id}"))
    });
    j.guard(
        "d asks; Esc and Cancel keep the reply, Enter deletes it, and the cursor falls to the comment above",
        asked && closed && stayed && cancelled && deleted,
        json!({ "stayed": stayed, "cancelled": cancelled, "at": keyboard(&d)["at"] }),
    );
    let folded = format!("review-show:{id}");
    press(&mut shell, "x");
    let (resolved, _) = shell.wait(SETTLE, |d| painted(d, &folded));
    let on_server =
        |c: &str| (read(&io, &client, &ws).comments.iter()).any(|k| k.id == c && k.resolved);
    let held_resolved = on_server(&id);
    press(&mut shell, "enter");
    let (shown, _) = shell.wait(SETTLE, |d| !painted(d, &folded));
    press(&mut shell, "x");
    let (reopened, _) = shell.wait(SETTLE, |_| !on_server(&id));
    j.guard(
        "x resolves and folds the thread, Enter shows it, and x reopens it",
        resolved && held_resolved && shown && reopened,
        json!({ "resolved": held_resolved, "shown": shown, "reopened": reopened }),
    );

    j.step("a draft survives Esc and a file change, and discarding it asks first");
    presses(&mut shell, &["n", "c"]);
    shell.type_text("Why 400?");
    let d = presses(&mut shell, &["escape"]);
    let left = keyboard(&d)["at"].clone();
    press(&mut shell, "bracketright");
    let (moved, _) = shell.wait(SETTLE, |d| review(d)["selected"] == "a/logo.bin");
    press(&mut shell, "bracketleft");
    let (back, d) = shell.wait(SETTLE, |d| shows(d, CALC));
    let kept = composer(&d, "line:o:40").map(|c| c["text"].clone());
    let found = keyboard(&presses(&mut shell, &["shift+n", "shift+n"]))["at"].clone();
    press(&mut shell, "d");
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "review-discard-confirm"));
    presses(&mut shell, &["left", "enter"]);
    let (spared, _) = shell.wait(SETTLE, |d| !painted(d, "review-discard-confirm"));
    let spared = spared && composer(&shell.dump(), "line:o:40").is_some();
    press(&mut shell, "d");
    shell.wait(SETTLE, |d| painted(d, "review-discard-confirm"));
    press(&mut shell, "enter");
    let (dropped, _) = shell.wait(SETTLE, |d| composer(d, "line:o:40").is_none());
    press(&mut shell, "c");
    let empty = composer(&shell.dump(), "line:o:40").is_some();
    press(&mut shell, "escape");
    let gone = composer(&shell.dump(), "line:o:40").is_none();
    j.guard(
        "Esc leaves the cursor on the draft, another file and back keep its text, and Next Comment finds it",
        left == "draft:line:o:40"
            && moved
            && back
            && kept == Some(json!("Why 400?"))
            && found == left,
        json!({ "left": left, "kept": kept, "found": found }),
    );
    j.guard(
        "d asks before it drops text, keeps it on Keep it, and an empty box closes on Esc unasked",
        asked && spared && dropped && empty && gone,
        json!({ "spared": spared, "dropped": dropped, "emptyGone": gone }),
    );

    j.step("the layout key is the one set in Settings; side by side, Left and Right pick the side");
    let default = review(&presses(&mut shell, &["m"]))["mode"].clone();
    let set = review(&presses(&mut shell, &["y"]))["mode"].clone();
    presses(&mut shell, &["home", "n", "right"]);
    let old = line(&presses(&mut shell, &["left"])).clone();
    let new = line(&presses(&mut shell, &["right"])).clone();
    presses(&mut shell, &["left", "left"]);
    let files_area = keyboard(&shell.dump())["area"].clone();
    presses(&mut shell, &["right", "y"]);
    j.guard(
        "m no longer toggles the layout and y does; Left goes new side, old side, files",
        default == "unified"
            && set == "split"
            && old == "o:10"
            && new == "m:10"
            && files_area == "files"
            && review(&shell.dump())["mode"] == "unified",
        json!({ "m": default, "y": set, "left": old, "right": new, "left twice": files_area }),
    );
    press(&mut shell, "shift+slash");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, "review-shortcuts"));
    press(&mut shell, "escape");
    let (unlisted, _) = shell.wait(SETTLE, |d| !painted(d, "review-shortcuts"));
    let moves = line(&presses(&mut shell, &["home"])).clone();
    j.guard(
        "? lists the shortcuts, Esc closes the list, and the review has the keys again",
        listed && unlisted && moves.as_str().is_some_and(|m| m != "o:10"),
        json!({ "home": moves }),
    );

    j.step("t shows the plan; Enter on a file there opens it");
    press(&mut shell, "t");
    let (planned, d) = shell.wait(SETTLE, |d| {
        review(d)["tab"] == "plan" && keyboard(d)["chip"] == CALC
    });
    let d2 = presses(&mut shell, &["enter"]);
    j.guard(
        "the plan's file is under the cursor, and Enter goes back to Files on it",
        planned
            && review(&d2)["tab"] == "files"
            && review(&d2)["selected"] == CALC
            && keyboard(&d2)["area"] == "files",
        json!({ "chip": keyboard(&d)["chip"], "selected": review(&d2)["selected"] }),
    );
    press(&mut shell, "g");
    let (by_task, _) = shell.wait(SETTLE, |d| review(d)["groupBy"] == "task");
    press(&mut shell, "g");
    let (by_folder, _) = shell.wait(SETTLE, |d| review(d)["groupBy"] == "folder");
    j.guard(
        "g groups the files by plan task and back",
        by_task && by_folder,
        json!({}),
    );

    j.step("a held arrow and Page Down go through a diff of over 9,000 rows");
    presses(&mut shell, &["home", "down", "down", "down"]);
    shell.wait(SETTLE, |d| shows(d, BIG));
    press(&mut shell, "enter");
    let from = review(&shell.dump())["pane"]["diff"]["cursor"]["row"].as_u64();
    let walk = held(&mut shell, "down", 200);
    let d = shell.dump();
    let to = review(&d)["pane"]["diff"]["cursor"]["row"].as_u64();
    let rows = review(&d)["pane"]["diff"]["rows"].as_u64();
    let at = line(&d).as_str().unwrap_or_default().to_string();
    let on_screen = painted(&d, &format!("diff-line:{at}"));
    j.note("held_down_big_diff_ms", walk);
    j.note("big_diff_rows", json!(rows));
    let pages = held(&mut shell, "pagedown", 60);
    j.note("held_pagedown_big_diff_ms", pages);
    let d = shell.dump();
    let paged = review(&d)["pane"]["diff"]["cursor"]["row"].as_u64();
    let d = presses(&mut shell, &["end"]);
    let last = review(&d)["pane"]["diff"]["cursor"]["row"].as_u64();
    j.guard(
        "200 repeats move 200 rows with the cursor on screen, Page Down goes further, and End is the last row",
        to == from.map(|r| r + 200)
            && on_screen
            && rows > Some(9000)
            && paged > to
            && last == rows.map(|r| r - 1),
        json!({ "moved": to.zip(from).map(|(to, from)| to - from) }),
    );

    j.step("v marks the file viewed and moves on, Shift+V unmarks one, Shift+A marks them all");
    presses(&mut shell, &["escape", "home"]);
    shell.wait(SETTLE, |d| shows(d, README));
    press(&mut shell, "v");
    let (viewed, d) = shell.wait(SETTLE, |d| review(d)["files"][0]["viewed"] == true);
    let next = review(&d)["selected"].clone();
    let one = read(&io, &client, &ws).viewed;
    presses(&mut shell, &["home", "shift+v"]);
    let (unmarked, _) = shell.wait(SETTLE, |d| review(d)["files"][0]["viewed"] == false);
    press(&mut shell, "shift+a");
    let (all, _) = shell.wait(START, |d| {
        review(d)["files"]
            .as_array()
            .is_some_and(|f| f.iter().all(|f| f["viewed"] == true))
    });
    j.guard(
        "the server holds each mark",
        viewed
            && next == CALC
            && one == [README.to_string()]
            && unmarked
            && all
            && read(&io, &client, &ws).viewed.len() == 124,
        json!({ "next": next, "all": all }),
    );

    j.step("s opens the submit box; its summary takes text, Alt+arrows pick the verdict");
    press(&mut shell, "s");
    let (open, d) = shell.wait(SETTLE, |d| painted(d, "review-submit-popover"));
    let default = review(&d)["submit"]["verdict"].clone();
    shell.type_text(EVERY_LETTER);
    press(&mut shell, "alt+up");
    let picked = review(&shell.dump())["submit"]["verdict"].clone();
    press(&mut shell, "escape");
    let d = shell.dump();
    let shut = review(&d)["submit"].is_null();
    let kept = keyboard(&d)["keptSummary"].clone();
    presses(&mut shell, &["end", "s"]);
    let again = review(&shell.dump())["submit"].clone();
    press(&mut shell, "mod+enter");
    let (sent, _) = shell.wait(SETTLE, |d| review(d)["submit"].is_null());
    let after = read(&io, &client, &ws);
    let round = after.rounds.last().cloned();
    j.guard(
        "Esc keeps the summary and verdict for the next s",
        open && default == "request_changes"
            && picked == "comment"
            && shut
            && kept == EVERY_LETTER
            && again["summary"] == EVERY_LETTER
            && again["verdict"] == "comment",
        json!({ "default": default, "picked": picked, "kept": kept, "again": again["verdict"] }),
    );
    j.guard(
        "Cmd/Ctrl+Enter submits it once, with that verdict and summary",
        sent && after.rounds.len() == 1
            && round.is_some_and(|r| {
                r.verdict == ReviewVerdict::Comment && r.summary.as_deref() == Some(EVERY_LETTER)
            })
            && after
                .comments
                .iter()
                .all(|c| c.state == ReviewCommentState::Saved),
        json!({ "rounds": after.rounds.len() }),
    );
    let moves = review(&presses(&mut shell, &["home"]))["selected"].clone();
    let runs = shell.dump()["shell"]["prompts"]["runs"].clone();
    j.guard(
        "the review has the keys again, and a prompt whose shortcut is c never ran from it",
        moves == README && (runs.is_null() || runs == 0),
        json!({ "home": moves, "runs": runs }),
    );

    j.step("the next-file key from inside a comment box keeps the draft and the keys");
    presses(&mut shell, &["home", "down"]);
    shell.wait(SETTLE, |d| shows(d, CALC));
    presses(&mut shell, &["enter", "home", "n", "n", "c"]);
    shell.type_text("half a thought");
    press(&mut shell, "shift+f7");
    let up = review(&presses(&mut shell, &["bracketleft"]))["selected"].clone();
    press(&mut shell, "bracketright");
    let (home, d) = shell.wait(SETTLE, |d| shows(d, CALC));
    let draft = text_of(&d, "line:o:40");
    j.guard(
        "the previous-change key leaves the box for the change it moves to",
        up == README && home && draft == "half a thought",
        json!({ "draft": draft, "previous": up }),
    );
    presses(&mut shell, &["enter", "end", "shift+p", "enter"]);
    press(&mut shell, if mac() { "ctrl+tab" } else { "ctrl+pagedown" });
    let (moved, d) = shell.wait(SETTLE, |d| review(d)["selected"] == "a/logo.bin");
    let draft = text_of(&d, "line:o:40");
    let next = review(&presses(&mut shell, &["bracketright"]))["selected"].clone();
    let back = review(&presses(&mut shell, &["escape", "home", "down"]))["selected"].clone();
    shell.wait(SETTLE, |d| shows(d, CALC));
    j.guard(
        "the draft is kept, and the next keys still move between files",
        moved && draft == "half a thought" && next == BIG && back == CALC,
        json!({ "draft": draft, "next": next, "back": back }),
    );

    j.step("the palette opened over a comment box gives the box back, and a held Esc closes only the palette");
    let found = keyboard(&presses(&mut shell, &["enter", "end", "shift+p"]))["at"].clone();
    press(&mut shell, "enter");
    let before = read(&io, &client, &ws).viewed.len();
    press(&mut shell, "mod+k");
    let (palette, _) = shell.wait(SETTLE, |d| d["shell"]["overlay"].is_object());
    hold(&mut shell, "escape");
    let d = shell.dump();
    let open = review(&d)["loaded"] == true && d["shell"]["overlay"].is_null();
    shell.type_text(", review");
    let d = shell.dump();
    let draft = text_of(&d, "line:o:40");
    j.guard(
        "the review stays open, and what is typed next lands in the box",
        palette
            && found == "draft:line:o:40"
            && open
            && draft == "half a thought, review"
            && review(&d)["selected"] == CALC
            && read(&io, &client, &ws).viewed.len() == before,
        json!({ "found": found, "open": open, "draft": draft }),
    );

    j.step("a second or held Cmd/Ctrl+Enter sends nothing but the box it was pressed in");
    presses(&mut shell, &["escape", "home", "n", "c"]);
    shell.type_text("Join these.");
    let send = keymap::keystroke("mod+enter", mac());
    hold(&mut shell, "mod+enter");
    shell.press_key(&send);
    let (sent, _) = shell.wait(SETTLE, |d| {
        composer(d, "line:o:10").is_none() && review(d)["unsent"] == json!(2)
    });
    let up = keyboard(&presses(&mut shell, &["end", "shift+p"]))["at"].clone();
    shell.press_key(&send);
    let (posted, d) = shell.wait(Duration::from_secs(1), |d| review(d)["unsent"] != json!(2));
    let after = read(&io, &client, &ws);
    let draft = text_of(&d, "line:o:40");
    j.guard(
        "one comment is posted, and the half-written one stays a draft",
        sent && up == "draft:line:o:40"
            && !posted
            && by_body(&after, "Join these.").is_some()
            && by_body(&after, "half a thought, review").is_none()
            && draft == "half a thought, review",
        json!({ "at": up, "draft": draft, "posted": posted }),
    );
    let note = by_body(&after, "Join these.")
        .map(|c| c.id)
        .unwrap_or_default();
    j.alias(&note, "$HELD");
    presses(&mut shell, &["d"]);
    shell.wait(SETTLE, |d| painted(d, "review-discard-confirm"));
    press(&mut shell, "enter");
    shell.wait(SETTLE, |d| composer(d, "line:o:40").is_none());
    presses(&mut shell, &["home", "n", "down"]);
    hold(&mut shell, "x");
    let (resolved, _) = shell.wait(SETTLE, |_| {
        (read(&io, &client, &ws).comments.iter()).any(|c| c.id == id && c.resolved)
    });
    let (flipped, _) = shell.wait(Duration::from_secs(1), |_| {
        (read(&io, &client, &ws).comments.iter()).any(|c| c.id == id && !c.resolved)
    });
    j.guard(
        "a held x resolves the thread once",
        resolved && !flipped,
        json!({ "resolved": resolved, "flipped": flipped }),
    );

    j.step("c opens its box while the diff still loads, and n waits for that file");
    presses(&mut shell, &["escape", "home"]);
    shell.wait(SETTLE, |d| shows(d, README));
    press(&mut shell, "enter");
    shell.link().stalled.store(true, Relaxed);
    let waits = review(&presses(&mut shell, &["n", "n", "n"]))["selected"].clone();
    press(&mut shell, "c");
    shell.type_text("v s x? this looks");
    let d = shell.dump();
    let early = text_of(&d, "pending");
    let quiet = review(&d)["selected"] == CALC && review(&d)["submit"].is_null();
    shell.link().stalled.store(false, Relaxed);
    let (landed, _) = shell.wait(SETTLE, |d| composer(d, "line:o:10").is_some());
    shell.type_text(" wrong");
    let d = shell.dump();
    let late = text_of(&d, "line:o:10");
    let drawn = painted(&d, "review-compose:line:o:10");
    press(&mut shell, "mod+enter");
    let (sent, _) = shell.wait(SETTLE, |d| review(d)["composers"] == json!([]));
    let after = read(&io, &client, &ws);
    let posted = by_body(&after, "v s x? this looks wrong");
    j.alias(
        posted.as_ref().map(|c| c.id.clone()).unwrap_or_default(),
        "$EARLY",
    );
    j.guard(
        "every letter is in the box before and after the diff arrives, none ran, and it posts on the first change",
        waits == CALC
            && early == "v s x? this looks"
            && quiet
            && landed
            && late == "v s x? this looks wrong"
            && drawn
            && sent
            && after.viewed.len() == before
            && after.rounds.len() == 1
            && posted.is_some_and(|c| c.path == CALC && c.line == 10),
        json!({ "n n n": waits, "early": early, "late": late, "drawn": drawn }),
    );
    presses(&mut shell, &["escape", "down"]);
    let (binary, _) = shell.wait(SETTLE, |d| review(d)["selected"] == "a/logo.bin");
    press(&mut shell, "c");
    shell.type_text("vs");
    ["v", "s", "a"].iter().for_each(|k| press(&mut shell, k));
    let d = shell.dump();
    j.guard(
        "c on a file that takes no comment runs none of the letters typed after it",
        binary
            && review(&d)["selected"] == "a/logo.bin"
            && review(&d)["submit"].is_null()
            && review(&d)["composers"] == json!([])
            && read(&io, &client, &ws).viewed.len() == before,
        json!({ "selected": review(&d)["selected"] }),
    );
    let steady: Vec<Value> = (0..8)
        .map(|_| {
            shell.advance_clock(Duration::from_millis(100));
            review(&presses(&mut shell, &["j"]))["selected"].clone()
        })
        .collect();
    j.guard(
        "steady presses of j move again within about a second",
        steady[0] == "a/logo.bin" && steady[7] == BIG,
        json!({ "first": steady[0], "last": steady[7] }),
    );

    j.step("Enter or e on a draft opens its box while its big file still loads");
    shell.wait(SETTLE, |d| shows(d, BIG));
    shell.advance_clock(Duration::from_secs(2));
    presses(&mut shell, &["enter", "end", "up", "c"]);
    shell.type_text("Look again");
    let deep = keyboard(&presses(&mut shell, &["escape"]))["at"].clone();
    let key = deep.as_str().unwrap_or_default().replace("draft:", "");
    let drawn = |d: &Value| painted(d, &format!("review-compose:{key}"));
    let ran = |d: &Value| {
        !review(d)["submit"].is_null()
            || painted(d, "review-discard-confirm")
            || review(d)["mode"] != "unified"
    };
    let on_its_way =
        |d: &Value| review(d)["selected"] == BIG && review(d)["pane"]["sides"] == json!("loading");
    let jump = |shell: &mut Shell| {
        press(shell, "bracketleft");
        shell.link().stalled.store(true, Relaxed);
        on_its_way(&presses(shell, &["shift+n"]))
    };
    let waits = jump(&mut shell);
    press(&mut shell, "enter");
    shell.type_text("sd");
    press(&mut shell, "enter");
    shell.type_text("sd");
    let d = shell.dump();
    let early = text_of(&d, &key);
    let quiet = !ran(&d) && on_its_way(&d) && drawn(&d);
    shell.link().stalled.store(false, Relaxed);
    let (landed, _) = shell.wait(SETTLE, |d| {
        shows(d, BIG) && drawn(d) && painted(d, "diff-line:m:5999")
    });
    shell.type_text("sd");
    let d = shell.dump();
    let late = text_of(&d, &key);
    j.guard(
        "s, d and Enter land in the box before the diff arrives, and it moves to its far line with the keys",
        waits
            && early == "Look againsd\nsd"
            && quiet
            && landed
            && late == "Look againsd\nsdsd"
            && keyboard(&d)["at"] == deep
            && drawn(&d)
            && !ran(&d),
        json!({ "at": deep, "early": early, "late": late, "quiet": quiet, "landed": landed }),
    );
    press(&mut shell, "escape");
    let waits = jump(&mut shell);
    press(&mut shell, "e");
    shell.type_text("sd");
    presses(&mut shell, &["escape", "c"]);
    shell.type_text("sd");
    press(&mut shell, if mac() { "ctrl+tab" } else { "ctrl+pagedown" });
    let away = review(&shell.dump())["selected"].clone();
    let back = review(&presses(&mut shell, &["bracketleft"]))["selected"].clone();
    shell.link().stalled.store(false, Relaxed);
    let (landed, d) = shell.wait(SETTLE, |d| shows(d, BIG));
    let edited = text_of(&d, &key);
    j.guard(
        "e opens it too, c goes back to it, and leaving the file before it loads keeps the text and the keys",
        waits
            && away == "m/file_000.rs"
            && back == BIG
            && landed
            && edited == "Look againsd\nsdsdsdsd"
            && !ran(&d),
        json!({ "edited": edited, "away": away, "back": back }),
    );
    presses(&mut shell, &["enter", "home", "n", "c"]);
    shell.type_text("Old side");
    press(&mut shell, "escape");
    let waits = jump(&mut shell);
    press(&mut shell, "enter");
    let loading_toast = shell.dump()["shell"]["toast"].clone();
    shell.type_text("sd");
    let d = shell.dump();
    let kept = (text_of(&d, "line:o:2"), text_of(&d, &key));
    let quiet = !ran(&d) && on_its_way(&d);
    shell.link().stalled.store(false, Relaxed);
    let (landed, d) = shell.wait(SETTLE, |d| {
        shows(d, BIG) && keyboard(d)["at"] == "draft:line:o:2"
    });
    j.guard(
        "with drafts on both sides Enter refuses with a warning toast until the diff says which is first, and no letter runs",
        waits
            && loading_toast["message"] == json!("This file is still loading")
            && loading_toast["tone"] == json!("warn")
            && kept == (json!("Old side"), json!("Look againsd\nsdsdsdsd"))
            && quiet
            && landed
            && !ran(&d),
        json!({
            "toast": { "message": loading_toast["message"], "tone": loading_toast["tone"] },
            "first": kept.0,
            "quiet": quiet,
            "at": keyboard(&d)["at"],
        }),
    );
    shell.advance_clock(Duration::from_secs(2));
    ["line:o:2", key.as_str()].into_iter().for_each(|draft| {
        press(&mut shell, "d");
        shell.wait(SETTLE, |d| painted(d, "review-discard-confirm"));
        press(&mut shell, "enter");
        shell.wait(SETTLE, |d| composer(d, draft).is_none());
        press(&mut shell, "shift+n");
    });
    press(&mut shell, "bracketleft");
    shell.link().stalled.store(true, Relaxed);
    let waits = on_its_way(&presses(&mut shell, &["bracketright", "c"]));
    shell.type_text("Left early");
    press(&mut shell, "escape");
    let waits = waits && jump(&mut shell);
    press(&mut shell, "enter");
    shell.type_text("sd");
    let d = shell.dump();
    let early = text_of(&d, "pending");
    let quiet = !ran(&d) && on_its_way(&d);
    press(&mut shell, "escape");
    shell.link().stalled.store(false, Relaxed);
    let (landed, d) = shell.wait(SETTLE, |d| {
        shows(d, BIG) && text_of(d, "line:o:2") == "Left earlysd"
    });
    j.guard(
        "Enter goes back to a comment that was left before its file ever loaded",
        waits && early == "Left earlysd" && quiet && landed && !ran(&d),
        json!({ "early": early, "quiet": quiet, "landed": landed }),
    );
    let window = shell.bounds().size;
    presses(&mut shell, &["home", "shift+n", "enter"]);
    for _ in 0..14 {
        press(&mut shell, "enter");
        shell.type_text("more");
    }
    press(&mut shell, "escape");
    let waits = jump(&mut shell);
    press(&mut shell, "enter");
    let [tall, short] = [2400.0, 800.0].map(|height| {
        shell.resize(1180.0, height);
        shell
            .bounds_of("review-compose:line:o:2")
            .map(|b| b.size.height)
    });
    let whole = tall.is_some() && short == tall;
    press(&mut shell, "escape");
    shell.link().stalled.store(false, Relaxed);
    let (landed, _) = shell.wait(SETTLE, |d| shows(d, BIG));
    shell.resize(f32::from(window.width), f32::from(window.height));
    j.guard(
        "a long draft shows down to its buttons while its file loads",
        waits && whole && landed,
        json!({ "waits": waits, "whole": whole, "landed": landed }),
    );
    presses(&mut shell, &["home", "shift+n", "d"]);
    shell.wait(SETTLE, |d| painted(d, "review-discard-confirm"));
    press(&mut shell, "enter");
    shell.wait(SETTLE, |d| review(d)["composers"] == json!([]));
    press(&mut shell, "escape");

    j.step("a review can't go out ahead of a comment that is still on its way");
    press(&mut shell, "home");
    shell.wait(SETTLE, |d| shows(d, README));
    shell.link().stalled.store(true, Relaxed);
    presses(&mut shell, &["down", "c"]);
    shell.type_text("Sent while it loads.");
    presses(&mut shell, &["mod+enter", "escape", "s", "alt+up"]);
    shell.type_text("Second round");
    let submit = review(&presses(&mut shell, &["mod+enter"]))["submit"].clone();
    shell.link().stalled.store(false, Relaxed);
    let (posted, d) = shell.wait(SETTLE, |d| review(d)["composers"] == json!([]));
    let held = review(&d)["submit"]["verdict"].clone();
    let rounds = read(&io, &client, &ws).rounds.len();
    press(&mut shell, "mod+enter");
    let (sent, _) = shell.wait(SETTLE, |d| review(d)["submit"].is_null());
    let after = read(&io, &client, &ws);
    let comment = by_body(&after, "Sent while it loads.");
    j.alias(
        comment.as_ref().map(|c| c.id.clone()).unwrap_or_default(),
        "$SLOW",
    );
    j.guard(
        "the submit box says why it waits, and the round takes the comment once it is posted",
        submit["sending"] == false
            && posted
            && held == "comment"
            && rounds == 1
            && sent
            && after.rounds.len() == 2
            && comment.is_some_and(|c| c.state == ReviewCommentState::Saved),
        json!({ "waiting": submit["waiting"], "rounds": [rounds, after.rounds.len()] }),
    );
    press(&mut shell, "escape");

    j.step("submitting a review notes any comment boxes still open and keeps them");
    press(&mut shell, "home");
    shell.wait(SETTLE, |d| shows(d, README));
    presses(&mut shell, &["down", "c"]);
    shell.type_text("Unsent draft box");
    presses(&mut shell, &["escape", "s"]);
    let (open_note_shown, d_open) = shell.wait(SETTLE, |d| {
        painted(d, "review-submit-popover") && painted(d, "review-submit-open-composers")
    });
    let open_count = review(&d_open)["submit"]["openComposers"].clone();
    press(&mut shell, "escape");
    shell.wait(SETTLE, |d| review(d)["submit"].is_null());
    let still_open = !review(&shell.dump())["composers"]
        .as_array()
        .is_none_or(Vec::is_empty);
    press(&mut shell, "d");
    shell.wait(SETTLE, |d| painted(d, "review-discard-confirm"));
    press(&mut shell, "enter");
    shell.wait(SETTLE, |d| review(d)["composers"] == json!([]));
    j.guard(
        "the submit dialog reports the open comment box and leaves it untouched",
        open_note_shown && open_count == json!(1) && still_open,
        json!({ "openComposers": open_count, "stillOpen": still_open }),
    );
    press(&mut shell, "escape");

    j.step("Ship asks for its own press of Enter, and only while every check is clear");
    read(&io, &client, &ws)
        .comments
        .into_iter()
        .filter(|c| c.parent_id.is_none())
        .for_each(|c| {
            io.handle()
                .block_on(client.delete_review_comment(ws.clone(), c.id))
                .expect("delete_review_comment");
        });
    let (ready, _) = shell.wait(SETTLE, |d| {
        d["shell"]["changes"]["ship"]["ready"] == true && review(d)["unsent"] == json!(0)
    });
    press(&mut shell, "mod+k");
    shell.type_text("ship");
    shell.wait(Duration::from_secs(1), |_| false);
    press(&mut shell, "down");
    shell.key("enter");
    (0..60).for_each(|_| {
        std::thread::sleep(Duration::from_millis(33));
        shell.advance_clock(Duration::from_millis(33));
        shell.key_held("enter");
    });
    shell.release("enter");
    let (asked, _) = shell.wait(SETTLE, |d| painted(d, "ship-check-ship"));
    let (left, d) = shell.wait(Duration::from_secs(2), |d| !painted(d, "ship-check-ship"));
    let clear = (0..3).all(|ix| !painted(&d, &format!("ship-check-action-{ix}")));
    let shipped = ships(&mut shell, &io, &client, &ws);
    j.guard(
        "Enter held from the palette opens a clear check and stops there",
        ready && asked && clear && !left && shipped == 0,
        json!({ "ready": ready, "asked": asked, "clear": clear, "closed": left, "sessions": shipped }),
    );
    write(
        &worktree,
        &[(README.to_string(), "# demo again\n".to_string())],
    );
    let (revoked, _) = shell.wait(SETTLE, |d| painted(d, "ship-check-action-0"));
    press(&mut shell, "enter");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "ship-check-ship"));
    let shipped = ships(&mut shell, &io, &client, &ws);
    j.guard(
        "a file changed under the open check takes Enter away from Ship",
        revoked && closed && shipped == 0,
        json!({ "revoked": revoked, "closed": closed, "sessions": shipped }),
    );
    press(&mut shell, "mod+shift+p");
    let (unviewed, _) = shell.wait(SETTLE, |d| painted(d, "ship-check-action-0"));
    press(&mut shell, "enter");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "ship-check-ship"));
    let shipped = ships(&mut shell, &io, &client, &ws);
    j.guard(
        "once a file is unviewed again, Enter in the check cancels",
        unviewed && closed && shipped == 0,
        json!({ "unviewed": unviewed, "closed": closed, "sessions": shipped }),
    );
    press(&mut shell, "home");
    shell.wait(SETTLE, |d| shows(d, README));

    j.step("Mod+Shift+A over the review opens the archived agents, then hands the keys back");
    press(&mut shell, "mod+shift+a");
    let opened = shell.dump()["extras"]["sessions"]["open"].clone();
    press(&mut shell, "mod+shift+a");
    let shut = shell.dump()["extras"]["sessions"]["open"].clone();
    let next = review(&presses(&mut shell, &["down"]))["selected"].clone();
    press(&mut shell, "home");
    let (back, _) = shell.wait(SETTLE, |d| shows(d, README));
    j.guard(
        "the next Down moves to the next file",
        opened == true && shut == false && next == CALC && back,
        json!({ "opened": opened, "shut": shut, "next": next }),
    );

    j.step("Esc goes back one step per press, however long it is held, and the chat gets its keys back");
    press(&mut shell, "enter");
    let one = presses(&mut shell, &["escape"]);
    let stepped = keyboard(&one)["area"].clone();
    press(&mut shell, "enter");
    let esc = keymap::keystroke("escape", mac());
    (0..20).for_each(|_| {
        shell.key_held(&esc);
        shell.advance_clock(Duration::from_millis(33));
    });
    let survived = keyboard(&shell.dump())["area"].clone();
    shell.release(&esc);
    shell.press_key(&esc);
    let (closed, _) = shell.wait(SETTLE, |d| review(d).is_null());
    shell.type_text("crex");
    let chat = |d: &Value| {
        d["shell"]["tabs"]["panes"][0]["tabs"][0]["view"]["composer"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    let typed = chat(&shell.dump());
    shell.clear_field();
    j.guard(
        "a held Esc leaves the diff and stops; the next press closes the review, and letters go to the chat",
        stepped == "files" && survived == "files" && closed && typed == "crex",
        json!({ "stepped": stepped, "survived": survived, "typed": typed }),
    );
    press(&mut shell, "mod+alt+j");
    let (ran, d) = shell.wait(START, |d| d["shell"]["prompts"]["last"]["title"] == "Chord");
    press(&mut shell, "mod+shift+r");
    let (reopened, _) = shell.wait(SETTLE, |d| review(d)["loaded"] == true);
    let again = review(&presses(&mut shell, &["end"]))["selected"].clone();
    press(&mut shell, "mod+shift+r");
    let (toggled, _) = shell.wait(SETTLE, |d| review(d).is_null());
    j.guard(
        "a prompt's own shortcut runs it, and the review's chord still toggles the review",
        ran && reopened && again == "m/file_119.rs" && toggled,
        json!({ "last": d["shell"]["prompts"]["last"]["title"], "end": again }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
