//! `review_lifecycle` through the GPUI review workspace, driven by clicks and keys: open it with the
//! chord, walk the file list and both diff layouts against an independent diff of the server's
//! sides, leave threads from the gutter, reply, resolve, keep threads through a binary file,
//! survive a failed send and keep one in flight, mark viewed, submit a comment round and then a
//! change request, and resume an ended implement session for the next. Needs `--features gpui`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use gpui::AppContext as _;
use hyprlayer_core::models::review::{ReviewCommentState, ReviewSide, ReviewVerdict};
use hyprlayer_core::runtime::reviews::{AddReviewCommentRequest, ReviewComment, ReviewView};
use hyprlayer_desktop::features::review::{Goto, request_open_at};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, mac, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::diff::{diff, row_json, split_json};

const SETTLE: Duration = Duration::from_secs(30);

const CALC_BASE: &str = "pub fn total(items: &[u32]) -> u32 {\n    let mut sum = 0;\n    for item in items {\n        sum += item;\n    }\n    sum\n}\n\npub fn label() -> &'static str {\n    \"total\"\n}\n";
const CALC_EDIT: &str = "pub fn total(items: &[u32]) -> u32 {\n    items.iter().sum()\n}\n\npub fn label() -> &'static str {\n    \"sum\"\n}\n";
const README_BASE: &str = "# demo\n\nA demo.\n";
const README_EDIT: &str = "# demo\n\nA demo of review.\n\nMore to come.\n";
const CALC: &str = "src/calc.rs";
const README: &str = "README.md";

fn all_tabs(dump: &Value) -> impl Iterator<Item = &Value> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
}

fn review(dump: &Value) -> Value {
    dump["shell"]["review"].clone()
}

/// Whether the pane's above-the-diff items hold this thread.
fn above(view: &Value, root: &str) -> bool {
    view["pane"]["above"]
        .as_array()
        .is_some_and(|a| a.iter().any(|i| i["thread"] == root))
}

fn composer<'a>(view: &'a Value, key: &str) -> Option<&'a Value> {
    view["composers"]
        .as_array()?
        .iter()
        .find(|c| c["key"] == key)
}

fn session_tab(dump: &Value, id: &str) -> bool {
    all_tabs(dump).any(|t| t["kind"] == "session" && t["key"] == id)
}

fn send_chord() -> &'static str {
    if mac() { "cmd-enter" } else { "ctrl-enter" }
}

fn read(io: &Io, client: &RpcClient, ws: &str) -> ReviewView {
    io.handle()
        .block_on(client.get_review(ws.to_string()))
        .expect("get_review")
}

/// `folderGroups`' walk: root files first, then each folder's, by path.
fn walk(review: &ReviewView) -> Vec<String> {
    let mut paths: Vec<String> = review.files.files.iter().map(|f| f.path.clone()).collect();
    paths.sort_by_key(|p| {
        let dir = p.rsplit_once('/').map_or("", |(d, _)| d).to_string();
        (!dir.is_empty(), dir.to_lowercase(), p.to_lowercase())
    });
    paths
}

fn comment_by<'a>(review: &'a ReviewView, body: &str) -> Vec<&'a ReviewComment> {
    review.comments.iter().filter(|c| c.body == body).collect()
}

fn write(worktree: &Path, rel: &str, content: &str) {
    let path = worktree.join(rel);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the dir");
    std::fs::write(path, content).expect("write a worktree file");
}

/// Clicks the gutter's "+", types into the composer it opens, and sends with the chord.
fn comment(shell: &mut Shell, side: &str, line: u32, body: &str) -> (bool, bool) {
    let clicked = shell.click(&format!("diff-add:{side}:{line}"));
    let key = format!("line:{side}:{line}");
    let (opened, _) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_some());
    shell.type_text(body);
    shell.key(send_chord());
    let (sent, _) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_none());
    (clicked && opened, sent)
}

#[test]
fn gpui_review() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_review", &sandbox);
    let claude = sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::SESSION_LIFECYCLE);
    let repo = sandbox.fixture_repo("demo", &[(README, README_BASE), (CALC, CALC_BASE)]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(client.announce_client("e2e".into(), "e2e".into(), vec![]))
        .expect("announce_client");
    let (project, view) = io.handle().block_on(async {
        let project = onboard_and_import(&mut j, &client, &sandbox, &repo).await;
        let view = create_workstream(&mut j, &client, &project, "Review in GPUI").await;
        (project, view)
    });
    let ws = text(&view, "/item/id");
    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
    let mut shell = Shell::open(&io, &sandbox);

    j.step("open the workstream, then its review with ws.review");
    write(&worktree, CALC, CALC_EDIT);
    write(&worktree, README, README_EDIT);
    let row = format!("projects:{project}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let row = format!("workstreams:{ws}");
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, &row));
    let opened = shown && shell.click(&row);
    let (page, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["workstream"] == json!(ws));
    j.guard(
        "the sidebar opens the workstream",
        listed && opened && page,
        json!({}),
    );
    let (keystroke, handled) = shell.chord("ws.review");
    j.note("ws.review", json!(keystroke));
    let (loaded, dump) = shell.wait(SETTLE, |d| {
        review(d)["loaded"] == json!(true) && review(d)["pane"]["sides"] == json!("shown")
    });
    let server_review = read(&io, &client, &ws);
    let walked = walk(&server_review);
    let view = review(&dump);
    let listed: Vec<String> = view["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str().map(str::to_string))
        .collect();
    j.guard(
        "the chord opens the review, which lists get_review's files in folder order",
        handled && loaded && listed == walked && walked == [README, CALC],
        json!({ "listed": listed, "server": walked }),
    );
    j.guard(
        "every listed file's row is painted, and the first file is selected",
        listed
            .iter()
            .all(|p| painted(&dump, &format!("review-file:{p}")))
            && view["selected"] == json!(README),
        json!({ "selected": view["selected"] }),
    );
    // The status bar's session controls belong to the focused pane, which the review replaces.
    let controls = |d: &Value| {
        !d["shell"]["controls"].is_null()
            || d["painted"].as_array().is_some_and(|p| {
                p.iter()
                    .any(|id| id.as_str().is_some_and(|id| id.starts_with("status:")))
            })
    };
    let reviewing_controls = controls(&dump);
    shell.chord("ws.review");
    let (closed, closed_dump) = shell.wait(SETTLE, |d| {
        review(d).is_null() && !painted(d, "review-back")
    });
    shell.chord("ws.review");
    let (reopened, _) = shell.wait(SETTLE, |d| review(d)["loaded"] == json!(true));
    let backed = shell.click("review-back");
    let (chat, _) = shell.wait(SETTLE, |d| review(d).is_null());
    shell.chord("ws.review");
    let (shown, dump) = shell.wait(SETTLE, |d| review(d)["loaded"] == json!(true));
    let review_tabs = all_tabs(&dump).filter(|t| t["kind"] == "review").count();
    j.guard(
        "the chord toggles the review over the panes, and ‹ Chat closes it, as no tab",
        closed && reopened && backed && chat && shown && review_tabs == 0,
        json!({ "closed": closed, "reopened": reopened, "back": backed && chat, "shown": shown, "review_tabs": review_tabs }),
    );
    j.guard(
        "the status bar's session controls go while the review shows and come back over the panes",
        !reviewing_controls && controls(&closed_dump) && !controls(&dump),
        json!({ "reviewing": reviewing_controls, "panes": controls(&closed_dump), "reopened": controls(&dump) }),
    );

    j.step("closing the review hands focus to the focused tab's composer, so typing lands there");
    let composed = |d: &Value| {
        all_tabs(d)
            .find(|t| t["kind"] == json!("session"))
            .and_then(|t| t["view"]["composer"]["text"].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let left = shell.click("review-back");
    let (back_at_chat, _) = shell.wait(SETTLE, |d| review(d).is_null());
    shell.type_text("Z");
    let typed = composed(&shell.dump());
    shell.clear_field();
    let cleared = composed(&shell.dump());
    shell.chord("ws.review");
    let (again, _) = shell.wait(SETTLE, |d| review(d)["loaded"] == json!(true));
    j.guard(
        "a character typed after ‹ Chat reaches the composer, not the page",
        left && back_at_chat && typed == "Z" && cleared.is_empty() && again,
        json!({ "typed": typed, "cleared": cleared }),
    );

    j.step("select a file: its diff paints what an independent diff of the server's sides gives");
    let clicked = shell.click(&format!("review-file:{CALC}"));
    let (selected, _) = shell.wait(SETTLE, |d| {
        review(d)["selected"] == json!(CALC)
            && review(d)["pane"]["path"] == json!(CALC)
            && review(d)["pane"]["sides"] == json!("shown")
            && review(d)["pane"]["diff"]["painted"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
    });
    let sides = io
        .handle()
        .block_on(client.review_file_sides(ws.clone(), CALC.into()))
        .expect("review_file_sides");
    let model = diff(&sides.original, &sides.modified);
    let unified: Vec<Value> = model
        .unified(&BTreeSet::new())
        .iter()
        .enumerate()
        .map(|(ix, r)| row_json(ix, r))
        .collect();
    let split: Vec<Value> = model
        .split(&BTreeSet::new())
        .iter()
        .enumerate()
        .map(|(ix, r)| split_json(ix, r))
        .collect();
    let dump = shell.dump();
    let pane = &review(&dump)["pane"]["diff"];
    j.guard(
        "unified: every row is painted and equals the independent diff's",
        clicked
            && selected
            && pane["mode"] == json!("unified")
            && pane["rows"] == json!(unified.len())
            && pane["painted"] == json!(unified),
        json!({ "rows": pane["rows"], "expected": unified.len(), "equal": pane["painted"] == json!(unified) }),
    );
    let lines = sides.modified.lines().count() as u32;
    j.guard(
        "the empty line after the final newline paints, with no gutter \"+\" the server couldn't anchor",
        painted(&dump, &format!("diff-line:m:{}", lines + 1))
            && !painted(&dump, &format!("diff-add:m:{}", lines + 1))
            && painted(&dump, &format!("diff-add:m:{lines}")),
        json!({ "server_lines": lines }),
    );
    let toggled = shell.click("review-mode:split");
    let (split_shown, dump) = shell.wait(SETTLE, |d| {
        review(d)["pane"]["diff"]["mode"] == json!("split")
            && review(d)["pane"]["diff"]["painted"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
    });
    let pane = &review(&dump)["pane"]["diff"];
    let original_lines = sides.original.lines().count() as u32;
    j.guard(
        "side by side: every row is painted and equals the independent diff's, and the choice is the shell's",
        toggled
            && split_shown
            && pane["rows"] == json!(split.len())
            && pane["painted"] == json!(split)
            && review(&dump)["mode"] == json!("split")
            && painted(&dump, &format!("diff-add:o:{original_lines}"))
            && !painted(&dump, &format!("diff-add:o:{}", original_lines + 1)),
        json!({ "rows": pane["rows"], "expected": split.len(), "equal": pane["painted"] == json!(split) }),
    );

    j.step("the gutter opens a composer under its line; the chord sends it as a thread");
    let added = sides
        .modified
        .lines()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let removed = sides
        .original
        .lines()
        .nth(2)
        .unwrap_or_default()
        .to_string();
    let (opened_a, sent_a) = comment(&mut shell, "m", 2, "Why sum here?");
    let (opened_b, sent_b) = comment(&mut shell, "o", 3, "The loop was clearer.");
    let after = read(&io, &client, &ws);
    let a = comment_by(&after, "Why sum here?");
    let b = comment_by(&after, "The loop was clearer.");
    let placed = |c: &[&ReviewComment], side: ReviewSide, line: u32, anchor: &str| {
        matches!(c, [c] if c.path == CALC
            && c.side == side
            && c.line == line
            && c.anchor_text == anchor
            && c.parent_id.is_none()
            && c.state == ReviewCommentState::Pending)
    };
    let root_a = a.first().map(|c| c.id.clone()).unwrap_or_default();
    let root_b = b.first().map(|c| c.id.clone()).unwrap_or_default();
    j.alias(&root_a, "$THREAD_A");
    j.alias(&root_b, "$THREAD_B");
    j.guard(
        "each composer opened, sent on the chord and closed, and the server holds both threads",
        opened_a && sent_a && opened_b && sent_b && after.comments.len() == 2,
        json!({ "comments": after.comments.len() }),
    );
    j.guard(
        "each thread carries its path, side, line and that line's text",
        placed(&a, ReviewSide::Modified, 2, &added)
            && placed(&b, ReviewSide::Original, 3, &removed),
        json!({ "added_anchor": added, "removed_anchor": removed }),
    );
    let (painted_threads, dump) = shell.wait(SETTLE, |d| {
        painted(d, &format!("review-thread:{root_a}"))
            && painted(d, &format!("review-thread:{root_b}"))
    });
    let blocks = review(&dump)["pane"]["diff"]["blocks"].clone();
    j.guard(
        "both threads paint under their own lines",
        painted_threads
            && blocks.as_array().is_some_and(|b| {
                b.iter().any(|b| b["side"] == "modified" && b["line"] == 2)
                    && b.iter().any(|b| b["side"] == "original" && b["line"] == 3)
            })
            && review(&dump)["unsent"] == json!(2),
        json!({ "blocks": blocks, "unsent": review(&dump)["unsent"] }),
    );

    j.step("reply to one thread and resolve the other");
    let replied = shell.click(&format!("review-reply:{root_a}"));
    let key = format!("reply:{root_a}");
    let (open, _) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_some());
    shell.type_text("Fine, keep it.");
    shell.key(send_chord());
    let (closed, _) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_none());
    let resolved = shell.click(&format!("review-resolve:{root_b}"));
    let (folded, dump) = shell.wait(SETTLE, |d| {
        painted(d, &format!("review-show:{root_b}"))
            && !painted(d, &format!("review-thread:{root_b}"))
    });
    let after = read(&io, &client, &ws);
    let reply = comment_by(&after, "Fine, keep it.");
    let root_b_now = after.comments.iter().find(|c| c.id == root_b);
    j.guard(
        "the reply joins thread A on the server, under its root's line",
        replied
            && open
            && closed
            && matches!(reply.as_slice(), [r] if r.parent_id.as_deref() == Some(root_a.as_str())
                && r.line == 2
                && r.side == ReviewSide::Modified),
        json!({ "replies": reply.len() }),
    );
    j.guard(
        "resolving thread B resolves its root and folds it to a Show row",
        resolved && folded && root_b_now.is_some_and(|c| c.resolved),
        json!({ "folded": folded }),
    );
    let shown = shell.click(&format!("review-show:{root_b}"));
    let (unfolded, _) = shell.wait(SETTLE, |d| painted(d, &format!("review-thread:{root_b}")));
    j.guard(
        "Show unfolds it again",
        shown && unfolded && painted(&dump, &format!("review-show:{root_b}")),
        json!({}),
    );

    j.step("a file the list calls binary shows its threads above, and under their lines once text");
    write(&worktree, CALC, &format!("{CALC_EDIT}\0"));
    let (lifted, dump) = shell.wait(SETTLE, |d| {
        let view = review(d);
        view["pane"]["path"] == json!(CALC)
            && above(&view, &root_a)
            && (painted(d, &format!("review-thread:{root_a}"))
                || painted(d, &format!("review-show:{root_a}")))
    });
    j.guard(
        "with src/calc.rs binary, thread A sits above the pane, where it paints, and no slot holds it",
        lifted && review(&dump)["pane"]["slots"] == json!([]),
        json!({ "slots": review(&dump)["pane"]["slots"] }),
    );
    let long = [1, 5].map(|line| {
        let added = client.add_review_comment(AddReviewCommentRequest {
            workstream_id: ws.clone(),
            path: CALC.into(),
            side: ReviewSide::Modified,
            line,
            anchor_text: String::new(),
            body: "A long comment on the total.\n\n".repeat(40),
            parent_id: None,
            reply_to_note_id: None,
        });
        io.handle().block_on(added).expect("add_review_comment").id
    });
    let (listed, _) = shell.wait(SETTLE, |d| {
        let view = review(d);
        long.iter().all(|id| above(&view, id))
    });
    shell.next_frames(2);
    let comments: Vec<_> = [&root_a, &root_b, &long[0], &long[1]]
        .into_iter()
        .filter_map(|id| shell.bounds_of(&format!("review-thread:{id}")))
        .collect();
    let message = shell.bounds_of("review-message");
    let footer = shell.bounds_of("review-pane-footer");
    let between = !comments.is_empty()
        && (message.zip(footer)).is_some_and(|(message, footer)| {
            comments.iter().all(|c| c.bottom() <= message.top()) && message.bottom() <= footer.top()
        });
    j.guard(
        "with two long comments over it, Binary file still sits between them and the footer",
        listed && between,
        json!({ "listed": listed, "between": between }),
    );
    for id in long {
        (io.handle()
            .block_on(client.delete_review_comment(ws.clone(), id)))
        .expect("delete_review_comment");
    }
    write(&worktree, CALC, CALC_EDIT);
    let (lowered, dump) = shell.wait(SETTLE, |d| {
        let view = review(d);
        !above(&view, &root_a)
            && view["pane"]["diff"]["blocks"]
                .as_array()
                .is_some_and(|b| b.iter().any(|b| b["side"] == "modified" && b["line"] == 2))
            && painted(d, &format!("review-thread:{root_a}"))
    });
    j.guard(
        "as text again, thread A paints under its line in the diff",
        lowered,
        json!({ "blocks": review(&dump)["pane"]["diff"]["blocks"] }),
    );

    j.step("a send that fails keeps the composer's text");
    let line = 6;
    let key = format!("line:m:{line}");
    shell.click(&format!("diff-add:m:{line}"));
    let (open, _) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_some());
    shell.type_text("Rename the label too.");
    shell.link().cut(true);
    let (lost, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    shell.key(send_chord());
    let (failed, dump) = shell.wait(SETTLE, |d| {
        composer(&review(d), &key).is_some_and(|c| c["error"].is_string() && c["sending"] == false)
    });
    let kept = composer(&review(&dump), &key)
        .cloned()
        .unwrap_or(Value::Null);
    j.guard(
        "with the link cut, the send fails and the composer stays open with its text and the error",
        open && lost && failed && kept["text"] == json!("Rename the label too."),
        json!({ "error": kept["error"], "text": kept["text"] }),
    );
    shell.link().cut(false);
    let (back, _) = shell.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == "connected" && review(d)["loaded"] == json!(true)
    });
    let retried = shell.click(&format!("review-compose-send:{key}"));
    let (sent, _) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_none());
    let after = read(&io, &client, &ws);
    j.guard(
        "once the link is back, Add to review sends it exactly once",
        back && retried && sent && comment_by(&after, "Rename the label too.").len() == 1,
        json!({ "copies": comment_by(&after, "Rename the label too.").len() }),
    );

    j.step("edit a pending comment, then delete it behind a confirm");
    let note = comment_by(&read(&io, &client, &ws), "Rename the label too.")
        .first()
        .map(|c| c.id.clone())
        .unwrap_or_default();
    j.alias(&note, "$COMMENT_C");
    let edit = shell.click(&format!("review-edit:{note}"));
    let key = format!("edit:{note}");
    let (editing, dump) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_some());
    let prefilled = composer(&review(&dump), &key).map(|c| c["text"].clone());
    shell.key(if mac() { "cmd-a" } else { "ctrl-a" });
    shell.type_text("Rename the label to sum.");
    shell.key(send_chord());
    let (saved, _) = shell.wait(SETTLE, |d| composer(&review(d), &key).is_none());
    let after = read(&io, &client, &ws);
    let edited = after.comments.iter().find(|c| c.id == note);
    j.guard(
        "Edit opens on the comment's text, and the chord saves the new body",
        edit && editing
            && prefilled == Some(json!("Rename the label too."))
            && saved
            && edited.is_some_and(|c| c.body == "Rename the label to sum."),
        json!({ "body": edited.map(|c| c.body.clone()) }),
    );
    let asked = shell.click(&format!("review-delete:{note}"));
    let (confirm, _) = shell.wait(SETTLE, |d| painted(d, "review-delete-confirm"));
    let kept = read(&io, &client, &ws)
        .comments
        .iter()
        .any(|c| c.id == note);
    let confirmed = shell.click("review-delete-confirm");
    let (gone, _) = shell.wait(SETTLE, |d| !painted(d, &format!("review-thread:{note}")));
    let after = read(&io, &client, &ws);
    j.guard(
        "Delete asks first, keeps the comment until confirmed, then removes it",
        asked
            && confirm
            && kept
            && confirmed
            && gone
            && after.comments.iter().all(|c| c.id != note),
        json!({ "comments": after.comments.len() }),
    );

    j.step(
        "a composer whose send is in flight survives Escape, Cancel, another + and a file switch",
    );
    let held = "line:m:1";
    shell.click("diff-add:m:1");
    let (open, _) = shell.wait(SETTLE, |d| composer(&review(d), held).is_some());
    shell.type_text("Name the total.");
    // Held replies keep the send in flight while the presses below land.
    shell.link().stalled.store(true, Relaxed);
    shell.key(send_chord());
    let sending = |d: &Value| {
        composer(&review(d), held)
            .is_some_and(|c| c["sending"] == true && c["text"] == "Name the total.")
    };
    let (in_flight, _) = shell.wait(SETTLE, sending);
    shell.key("escape");
    let escaped = sending(&shell.dump());
    shell.click(&format!("review-compose-cancel:{held}"));
    let cancelled = sending(&shell.dump());
    shell.click("diff-add:m:5");
    let (second, dump) = shell.wait(SETTLE, |d| composer(&review(d), "line:m:5").is_some());
    let beside = sending(&dump);
    shell.click(&format!("review-file:{README}"));
    let (switched, dump) = shell.wait(SETTLE, |d| review(d)["pane"]["path"] == json!(README));
    let kept = sending(&dump) && composer(&review(&dump), "line:m:5").is_none();
    shell.link().stalled.store(false, Relaxed);
    let (landed, _) = shell.wait(SETTLE, |d| composer(&review(d), held).is_none());
    let copies = comment_by(&read(&io, &client, &ws), "Name the total.").len();
    j.guard(
        "Escape, Cancel and another \"+\" leave the sending composer and its text, a file switch keeps it while dropping the idle one, and it closes once its one comment lands",
        open && in_flight
            && escaped
            && cancelled
            && second
            && beside
            && switched
            && kept
            && landed
            && copies == 1,
        json!({ "escaped": escaped, "cancelled": cancelled, "beside": beside, "kept": kept, "copies": copies }),
    );
    shell.click(&format!("review-file:{CALC}"));
    shell.wait(SETTLE, |d| {
        review(d)["pane"]["path"] == json!(CALC)
            && review(d)["pane"]["diff"]["painted"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
    });

    j.step("mark viewed, then next");
    let next = shell.click("review-next");
    let (moved, dump) = shell.wait(SETTLE, |d| {
        review(d)["selected"] == json!(README)
            && review(d)["files"]
                .as_array()
                .is_some_and(|f| f.iter().any(|f| f["path"] == CALC && f["viewed"] == true))
    });
    let after = read(&io, &client, &ws);
    j.guard(
        "\"Mark viewed, next\" marks the file viewed on the server and moves to the next unviewed one",
        next && moved && after.viewed == [CALC.to_string()],
        json!({ "viewed": after.viewed, "selected": review(&dump)["selected"] }),
    );

    j.step("submit a comment round");
    let opened = shell.click("review-submit");
    let (popover, dump) = shell.wait(SETTLE, |d| painted(d, "review-submit-popover"));
    let default = review(&dump)["submit"]["verdict"].clone();
    shell.click("review-verdict:comment");
    shell.link().stalled.store(true, Relaxed);
    let sent = shell.click("review-submit-send");
    let (sending, _) = shell.wait(SETTLE, |d| review(d)["submit"]["sending"] == json!(true));
    shell.click("review-summary");
    shell.key("escape");
    shell.click("review-submit-cancel");
    shell.click("review-submit");
    let dump = shell.dump();
    let stayed = painted(&dump, "review-submit-popover")
        && review(&dump)["submit"]["sending"] == json!(true);
    shell.link().stalled.store(false, Relaxed);
    let (closed, _) = shell.wait(SETTLE, |d| review(d)["submit"].is_null());
    let after = read(&io, &client, &ws);
    let round = after.rounds.last();
    j.guard(
        "with comments unsent and no agent busy, the popover defaults to request changes",
        opened && popover && default == json!("request_changes"),
        json!({ "default": default }),
    );
    j.guard(
        "while the round sends, Escape, Cancel and Submit review leave the popover open",
        sending && stayed,
        json!({ "stayed": stayed }),
    );
    j.guard(
        "Comment saves the pending comments on round 1 and closes the popover",
        sent && closed
            && round.is_some_and(|r| r.number == 1 && r.verdict == ReviewVerdict::Comment)
            && after
                .comments
                .iter()
                .all(|c| c.state == ReviewCommentState::Saved),
        json!({ "rounds": after.rounds.len() }),
    );
    shell.click("review-submit");
    let (reopened, _) = shell.wait(SETTLE, |d| painted(d, "review-verdict:comment"));
    shell.click("review-verdict:comment");
    let send_bounds = shell.bounds_of("review-submit-send");
    let (button_fg_dark, button_bg_accent) = shell
        .cx
        .update_window(shell.window.into(), |_, window, cx| {
            let t = hyprlayer_ui::theme::tokens(cx);
            let slant =
                send_bounds.and_then(|b| hyprlayer_ui::track::Tracker::slanted_at(cx, b.center()));
            let fg_ok = match slant {
                Some(s) => s.text == t.accent_ink || s.text == hyprlayer_ui::slanted::faded_ink(&t),
                None => gpui_component::Theme::global(cx).button_primary_foreground == t.accent_ink,
            };
            let bg_ok = slant
                .is_some_and(|s| s.fill == t.accent || s.fill == t.accent.opacity(0.5))
                || send_bounds.is_some_and(|b| {
                    let c = b.center().scale(window.scale_factor());
                    window.painted_quads().iter().any(|q| {
                        q.bounds.contains(&c)
                            && (q.background == gpui::Background::from(t.accent)
                                || q.background == gpui::Background::from(t.accent.opacity(0.5)))
                    })
                });
            (fg_ok, bg_ok)
        })
        .unwrap_or((false, false));
    shell.click("review-submit-cancel");
    let (_, _) = shell.wait(SETTLE, |d| review(d)["submit"].is_null());
    j.guard(
        "disabled primary submit button uses accent fill and dark ink",
        reopened && button_fg_dark && button_bg_accent,
        json!({ "fgDark": button_fg_dark, "bgAccent": button_bg_accent }),
    );

    j.step(
        "submit a change request: the implement agent receives it once and the round is delivered",
    );
    let implement = io.handle().block_on(launch_implement(&client, &ws));
    let (_, _) = shell.wait(SETTLE, |d| review(d)["agent"] == json!("Claude Code"));
    shell.click("review-submit");
    let (open, _) = shell.wait(SETTLE, |d| painted(d, "review-verdict:request_changes"));
    shell.click("review-verdict:request_changes");
    let sent = shell.click("review-submit-send");
    let (submitted, _) = shell.wait(SETTLE, |d| {
        review(d)["submit"].is_null() && review(d)["delivering"] == json!(false)
    });
    let (settled, dump) = shell.wait(SETTLE, |d| {
        review(d)["status"] == json!("Changes requested") && review(d)["delivering"] == json!(false)
    });
    let after = read(&io, &client, &ws);
    let round = after.rounds.last().cloned();
    let message = round
        .as_ref()
        .and_then(|r| r.message.clone())
        .unwrap_or_default();
    j.guard(
        "submit_review takes round 2 as a change request and returns the message to deliver",
        open && sent
            && submitted
            && round.as_ref().is_some_and(|r| {
                r.number == 2 && r.verdict == ReviewVerdict::RequestChanges && r.comment_count == 4
            })
            && message.contains("Why sum here?"),
        json!({ "round": round.as_ref().map(|r| r.number), "comments": round.as_ref().map(|r| r.comment_count) }),
    );
    let delivered = {
        let turns = logged_turns(&mut shell, &sandbox, &implement, &message);
        let copies = turns.iter().filter(|t| **t == message).count();
        j.note("implement_turns", json!(turns.len()));
        copies == 1
            && round.as_ref().is_some_and(|r| r.delivered)
            && after.status == hyprlayer_core::models::review::ReviewStatus::ChangesRequested
            && review(&dump)["status"] == json!("Changes requested")
            && session_tab(&dump, &implement)
    };
    j.note("delivery_status", review(&dump)["status"].clone());
    j.guard(
        "with a live implement session it takes the message once, the round is marked delivered and its tab opens",
        settled && delivered,
        json!({}),
    );

    j.step("the review's status stays on one line at 1180 wide");
    let window = shell.bounds().size;
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, "review-status"));
    shell.chord("view.zoomIn");
    let [wide, narrow] = [1920.0, 1180.0].map(|width| {
        shell.resize(width, 900.0);
        shell.bounds_of("review-status").map(|b| b.size.height)
    });
    let submit = shell.bounds_of("review-submit").map(|b| b.right());
    let edge = shell.bounds().size.width;
    shell.chord("view.zoomReset");
    shell.resize(f32::from(window.width), f32::from(window.height));
    j.guard(
        "Changes requested is as tall as it is with room to spare, and Submit review stays in the window",
        shown && wide.is_some() && narrow == wide && submit.is_some_and(|right| right <= edge),
        json!({ "shown": shown, "oneLine": narrow == wide }),
    );

    j.step("at 1180 wide and the largest text the review's controls stay apart and in reach");
    let controls = [
        "review-mark-all",
        "review-submit",
        "review-ship",
        "review-file-viewed",
        "review-mode:unified",
        "review-mode:split",
        "review-next",
    ];
    let laid = |shell: &mut Shell| controls.map(|id| shell.bounds_of(id));
    let normal = laid(&mut shell);
    shell.resize(1180.0, 900.0);
    for _ in 0..4 {
        shell.chord("view.zoomIn");
    }
    let largest = laid(&mut shell);
    let list = shell.bounds_of("review-filter").map(|b| b.right());
    shell.chord("view.zoomReset");
    shell.resize(f32::from(window.width), f32::from(window.height));
    let drawn: Vec<&str> = (controls.iter().zip(&normal))
        .filter_map(|(id, b)| b.map(|_| *id))
        .collect();
    let zoomed = (normal[2].zip(largest[2])).map_or(f32::MAX, |(n, l)| l.size.width / n.size.width);
    let cut: Vec<&str> = (controls.iter().zip(normal.iter().zip(&largest)))
        .filter(|(id, (normal, largest))| {
            normal.is_some_and(|normal| {
                largest.is_none_or(|b| {
                    **id != "review-next" && b.size.width < normal.size.width * zoomed * 0.98
                })
            })
        })
        .map(|(id, _)| *id)
        .collect();
    let shown: Vec<_> = largest.iter().flatten().collect();
    let apart =
        (shown.iter().enumerate()).all(|(i, a)| shown[i + 1..].iter().all(|b| !a.intersects(b)));
    let beside = (largest[6].zip(list)).is_none_or(|(next, list)| next.left() > list);
    j.guard(
        "none is cut short or over another, and the footer's button stays right of the file list",
        cut.is_empty() && apart && beside,
        json!({ "drawn": drawn, "cut": cut, "apart": apart, "besideTheList": beside }),
    );

    j.step("an ended implement session is resumed for the next change request, not replaced");
    let resumed = resume(&mut j, &io, &mut shell, &client, &sandbox, &ws, &implement);
    j.guard(
        "with a stub agent killed, a change request (the default verdict) reaches that same session once, resumed, and starts no general session",
        resumed,
        json!({}),
    );

    j.step(
        "Resend relaunches the general session whose launch failed, rather than starting another",
    );
    let (relaunched, evidence) = relaunch(&mut j, &io, &mut shell, &client, &sandbox, &ws, &claude);
    j.guard(
        "with no harness to launch, the round's own general session fails and Resend, once the harness is back, delivers into it: one general session, which took the text once",
        relaunched,
        evidence,
    );

    j.step("a review asked for another workstream goes to it, then to the file asked for");
    let other = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Elsewhere"));
    let elsewhere = PathBuf::from(text(&other, "/item/worktreePath"));
    write(&elsewhere, README, README_EDIT);
    write(&elsewhere, CALC, CALC_EDIT);
    let other = text(&other, "/item/id");
    j.alias(&other, "$OTHER");
    let listed = format!("workstreams:{other}");
    let (known, before) = shell.wait(SETTLE, |d| painted(d, &listed));
    let target = other.clone();
    shell.nav(move |n, _, cx| {
        if let Some(w) = n.workstream(&target, cx) {
            let goto = Goto {
                file: Some(CALC.into()),
                ..Goto::default()
            };
            request_open_at(&w.item, goto, cx);
        }
    });
    let (arrived, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["workstream"] == json!(other) && review(d)["selected"] == json!(CALC)
    });
    j.guard(
        "the app moves to the asked workstream and opens its review on the asked file",
        known && before["shell"]["route"]["workstream"] != json!(other) && arrived,
        json!({ "arrived": arrived, "selected": review(&d)["selected"] }),
    );

    shell.quit();
    drop(server);
    j.finish();
}

/// The implement session ends; the next change request resumes it rather than starting another.
fn resume(
    j: &mut Journey,
    io: &Io,
    shell: &mut Shell,
    client: &RpcClient,
    sandbox: &Sandbox,
    ws: &str,
    implement: &str,
) -> bool {
    use hyprlayer_core::{SessionState, Stage};

    let (back, _) = shell.wait(SETTLE, |d| painted(d, "diff-add:m:3"));
    let (opened, sent) = comment(shell, "m", 3, "Say what it reviews.");
    io.handle()
        .block_on(client.kill_session(implement.to_string()))
        .expect("kill_session");
    let (ended, _) = shell.wait(SETTLE, |d| {
        d["lists"]["sessions"]
            .as_array()
            .is_some_and(|s| s.iter().all(|r| r["key"] != json!(implement)))
    });
    let killed = io
        .handle()
        .block_on(client.list_sessions(ws.to_string()))
        .expect("list_sessions")
        .iter()
        .any(|s| s.id == implement && s.state == SessionState::Killed);
    shell.click("review-submit");
    let (open, dump) = shell.wait(SETTLE, |d| painted(d, "review-verdict:request_changes"));
    let default = review(&dump)["submit"]["verdict"].clone();
    shell.click("review-submit-send");
    let (delivered, dump) = shell.wait(SETTLE, |d| {
        review(d)["delivering"] == json!(false)
            && read(io, client, ws)
                .rounds
                .last()
                .is_some_and(|r| r.number == 3 && r.delivered)
    });
    let message = read(io, client, ws)
        .rounds
        .last()
        .and_then(|r| r.message.clone())
        .unwrap_or_default();
    let copies = logged_turns(shell, sandbox, implement, &message)
        .iter()
        .filter(|t| **t == message)
        .count();
    let sessions = io
        .handle()
        .block_on(client.list_sessions(ws.to_string()))
        .expect("list_sessions");
    let general = sessions
        .iter()
        .filter(|s| s.stage == Stage::General)
        .count();
    let resumed = sessions
        .iter()
        .find(|s| s.id == implement)
        .map(|s| s.state.as_str());
    let tab = session_tab(&dump, implement);
    j.note(
        "resume",
        json!({ "copies": copies, "general": general, "killed": killed, "state": resumed, "tab": tab }),
    );
    back && opened
        && sent
        && ended
        && killed
        && open
        && default == json!("request_changes")
        && delivered
        && message.contains("Say what it reviews.")
        && copies == 1
        && general == 0
        && resumed.is_some_and(|s| s != "killed")
        && tab
}

/// With the harness gone the implement session can't resume and the round's own general session
/// fails to launch; once it is back, Resend relaunches that session.
fn relaunch(
    j: &mut Journey,
    io: &Io,
    shell: &mut Shell,
    client: &RpcClient,
    sandbox: &Sandbox,
    ws: &str,
    claude: &Path,
) -> (bool, Value) {
    use hyprlayer_core::Stage;

    let earlier: Vec<String> = io
        .handle()
        .block_on(client.list_sessions(ws.to_string()))
        .expect("list_sessions")
        .into_iter()
        .map(|s| s.id)
        .collect();
    // The general sessions this step started.
    let general = || {
        io.handle()
            .block_on(client.list_sessions(ws.to_string()))
            .expect("list_sessions")
            .into_iter()
            .filter(|s| s.stage == Stage::General && !earlier.contains(&s.id))
            .collect::<Vec<_>>()
    };
    // Above round 3's thread, which can push later lines out of view.
    let (back, _) = shell.wait(SETTLE, |d| painted(d, "diff-add:m:1"));
    let (opened, sent) = comment(shell, "m", 1, "Say when.");
    let implement = io
        .handle()
        .block_on(client.list_sessions(ws.to_string()))
        .expect("list_sessions")
        .into_iter()
        .find(|s| s.stage == Stage::Implement)
        .map(|s| s.id)
        .unwrap_or_default();
    // Not live already when round 3 missed it.
    let _ = io.handle().block_on(client.kill_session(implement.clone()));
    let (ended, _) = shell.wait(SETTLE, |d| {
        d["lists"]["sessions"]
            .as_array()
            .is_some_and(|s| s.iter().all(|r| r["key"] != json!(implement)))
    });
    let parked = claude.with_extension("off");
    std::fs::rename(claude, &parked).expect("take the harness away");
    shell.click("review-submit");
    shell.wait(SETTLE, |d| painted(d, "review-submit-send"));
    shell.click("review-submit-send");
    let (stopped, _) = shell.wait(SETTLE, |d| {
        review(d)["status"] == json!("Not delivered · Resend")
            && review(d)["delivering"] == json!(false)
    });
    let failed = general();
    std::fs::rename(&parked, claude).expect("bring the harness back");
    let resent = shell.click("review-resend");
    let (delivered, dump) = shell.wait(SETTLE, |d| {
        review(d)["delivering"] == json!(false)
            && review(d)["status"] == json!("Changes requested")
            && read(io, client, ws)
                .rounds
                .last()
                .is_some_and(|r| r.number == 4 && r.delivered)
    });
    let message = read(io, client, ws)
        .rounds
        .last()
        .and_then(|r| r.message.clone())
        .unwrap_or_default();
    let after = general();
    let own = after.first().map(|s| s.id.clone()).unwrap_or_default();
    let copies = logged_turns(shell, sandbox, &own, &message)
        .iter()
        .filter(|t| **t == message)
        .count();
    let tab = session_tab(&dump, &own);
    let evidence = json!({
        "steps": [back, opened, sent, ended, stopped, resent, delivered],
        "failed": failed.iter().map(|s| s.state.as_str()).collect::<Vec<_>>(),
        "general": after.len(),
        "relaunched": matches!((failed.first(), after.first()), (Some(f), Some(a)) if f.id == a.id),
        "copies": copies,
        "tab": tab,
        "status": review(&dump)["status"],
    });
    let ok = back
        && opened
        && sent
        && ended
        && stopped
        && matches!((failed.as_slice(), after.as_slice()), ([f], [a])
            if f.state == hyprlayer_core::SessionState::SpawnFailed && a.id == f.id)
        && resent
        && delivered
        && message.contains("Say when.")
        && copies == 1
        && tab;
    j.note("relaunch", evidence.clone());
    // A timed success toast may be gone by now; a failure's stays, and says why.
    let evidence = match ok {
        true => evidence,
        false => json!({ "toast": dump["shell"]["toast"], "outcome": evidence }),
    };
    (ok, evidence)
}

/// A live implement session on the stub, its first turn done.
async fn launch_implement(client: &RpcClient, ws: &str) -> String {
    use hyprlayer_core::{Harness, SessionEvent, Stage};
    use hyprlayer_server::streams::StreamStartOpts;
    let (session, _, _, mut events) = client
        .start_stage_session_stream(
            ws.to_string(),
            Stage::Implement,
            "E2E_IMPLEMENT".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    client
        .launch_and_converse(session.id.clone())
        .await
        .expect("launch_and_converse");
    let _ = tokio::time::timeout(SETTLE, async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return;
            }
        }
    })
    .await;
    session.id
}

// WHY: delivery is marked once the server has written the turn, which a stub still starting up has not read.
fn logged_turns(shell: &mut Shell, sandbox: &Sandbox, session: &str, message: &str) -> Vec<String> {
    shell.wait(SETTLE, |_| {
        user_turns(sandbox, session).iter().any(|t| t == message)
    });
    user_turns(sandbox, session)
}

/// Every user turn the stub received for a session, in order.
fn user_turns(sandbox: &Sandbox, session: &str) -> Vec<String> {
    std::fs::read_to_string(sandbox.root.join("harness.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["type"] == json!("user") && line["session_id"] == json!(session))
        .map(|line| text(&line, "/message/content"))
        .collect()
}
