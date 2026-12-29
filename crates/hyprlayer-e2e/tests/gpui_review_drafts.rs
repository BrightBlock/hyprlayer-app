use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use hyprlayer_core::runtime::reviews::ReviewView;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, mac, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const A: &str = "a.txt";
const B: &str = "b.txt";
const GONE: &str = "gone.txt";
const GONE_TOO: &str = "gone_too.txt";

fn body(name: &str, sixth: Option<&str>) -> String {
    (1..=12)
        .map(|n| match (n, sixth) {
            (6, Some(text)) => format!("{text}\n"),
            _ => format!("{name} line {n}\n"),
        })
        .collect()
}

fn write(worktree: &Path, rel: &str, content: &str) {
    std::fs::write(worktree.join(rel), content).expect("write a worktree file");
}

fn review(d: &Value) -> &Value {
    &d["shell"]["review"]
}

fn composers(d: &Value) -> &[Value] {
    review(d)["composers"].as_array().map_or(&[], Vec::as_slice)
}

fn composer<'a>(d: &'a Value, text: &str) -> Option<&'a Value> {
    composers(d).iter().find(|c| c["text"] == text)
}

fn texts(d: &Value) -> Vec<&str> {
    let mut texts: Vec<&str> = (composers(d).iter())
        .filter_map(|c| c["text"].as_str())
        .collect();
    texts.sort_unstable();
    texts
}

fn placed(d: &Value, side: &str, line: u32, key: &str) -> bool {
    (review(d)["pane"]["slots"].as_array().into_iter().flatten())
        .filter(|s| s["side"] == side && s["line"] == line)
        .flat_map(|s| s["items"].as_array().into_iter().flatten())
        .any(|i| i["composer"] == key)
}

fn above(d: &Value, key: &str) -> usize {
    (review(d)["pane"]["above"].as_array().into_iter().flatten())
        .filter(|i| i["composer"] == key)
        .count()
}

fn shows(d: &Value, path: &str) -> bool {
    review(d)["pane"]["path"] == path
        && review(d)["pane"]["diff"]["painted"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
}

fn read(io: &Io, client: &RpcClient, ws: &str) -> ReviewView {
    io.handle()
        .block_on(client.get_review(ws.to_string()))
        .expect("get_review")
}

fn bodies(io: &Io, client: &RpcClient, ws: &str) -> Vec<String> {
    let mut bodies: Vec<String> = (read(io, client, ws).comments.into_iter())
        .map(|c| c.body)
        .collect();
    bodies.sort_unstable();
    bodies
}

fn open_review(shell: &mut Shell, ws: &str) -> bool {
    shell.resize(1400., 1400.);
    let listed = shell
        .wait(SETTLE, |d| {
            d["lists"]["workstreams"]
                .as_array()
                .is_some_and(|w| w.iter().any(|w| w["key"] == json!(ws)))
        })
        .0;
    shell.nav(|n, _, cx| n.open_workstream(ws, cx));
    let shown = shell
        .wait(SETTLE, |d| d["shell"]["route"]["workstream"] == json!(ws))
        .0;
    shell.chord("ws.review");
    listed && shown && shell.wait(SETTLE, |d| shows(d, A)).0
}

fn show(shell: &mut Shell, path: &str) -> bool {
    shell.click(&format!("review-file:{path}")) && shell.wait(SETTLE, |d| shows(d, path)).0
}

fn draft(shell: &mut Shell, button: &str, key: &str, body: &str) -> bool {
    let clicked = shell.click(button);
    let (opened, _) = shell.wait(SETTLE, |d| composers(d).iter().any(|c| c["key"] == key));
    shell.type_text(body);
    clicked && opened
}

fn send(shell: &mut Shell) {
    shell.key(if mac() { "cmd-enter" } else { "ctrl-enter" });
}

#[test]
fn gpui_review_drafts() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_review_drafts", &sandbox);
    let (a, b) = (body("a", None), body("b", None));
    let repo = sandbox.fixture_repo("demo", &[(A, &a), (B, &b)]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut workstream = |title: &str| {
        let created = io
            .handle()
            .block_on(create_workstream(&mut j, &client, &project, title));
        let worktree = PathBuf::from(text(&created, "/item/worktreePath"));
        write(&worktree, A, &body("a", Some("a new 6")));
        (text(&created, "/item/id"), worktree)
    };
    let (ws, worktree) = workstream("Drafts");
    let (other, elsewhere_tree) = workstream("Elsewhere");
    j.alias(&ws, "$WS");
    j.alias(&other, "$OTHER");
    write(&worktree, B, &body("b", Some("b new 6")));
    write(&worktree, GONE, "gone line 1\n");
    write(&worktree, GONE_TOO, "gone too line 1\n");

    j.step(
        "two comments are posted, then seven drafts are left open: on lines, a reply and an edit",
    );
    let mut shell = Shell::open(&io, &sandbox);
    let opened = open_review(&mut shell, &ws);
    let posted = [(6, "Posted one"), (7, "Posted two")].map(|(line, body)| {
        let key = format!("line:m:{line}");
        let opened = draft(&mut shell, &format!("diff-add:m:{line}"), &key, body);
        send(&mut shell);
        opened && shell.wait(SETTLE, |d| composers(d).is_empty()).0
    });
    let on_server = read(&io, &client, &ws);
    let id = |body: &str| {
        (on_server.comments.iter().find(|c| c.body == body))
            .map(|c| c.id.clone())
            .unwrap_or_default()
    };
    let (one, two) = (id("Posted one"), id("Posted two"));
    j.alias(&one, "$ONE");
    j.alias(&two, "$TWO");
    let (reply, edit) = (format!("reply:{one}"), format!("edit:{two}"));
    let mut drafted = vec![
        draft(&mut shell, "diff-add:m:5", "line:m:5", "On a line"),
        draft(
            &mut shell,
            &format!("review-reply:{one}"),
            &reply,
            "In reply",
        ),
        draft(&mut shell, &format!("review-edit:{two}"), &edit, " edited"),
    ];
    drafted.push(show(&mut shell, B));
    drafted.push(draft(
        &mut shell,
        "diff-add:m:7",
        "line:m:7",
        "On a line that moves",
    ));
    drafted.push(draft(
        &mut shell,
        "diff-add:m:6",
        "line:m:6",
        "On a line that goes",
    ));
    drafted.push(show(&mut shell, GONE_TOO));
    drafted.push(draft(
        &mut shell,
        "diff-add:m:1",
        "line:m:1",
        "On a second file that goes",
    ));
    drafted.push(show(&mut shell, GONE));
    drafted.push(draft(
        &mut shell,
        "diff-add:m:1",
        "line:m:1",
        "On a file that goes",
    ));
    let all = [
        "In reply",
        "On a file that goes",
        "On a line",
        "On a line that goes",
        "On a line that moves",
        "On a second file that goes",
        "Posted two edited",
    ];
    let d = shell.dump();
    j.guard(
        "seven boxes hold text, and the server holds only the posted comments",
        opened
            && posted == [true; 2]
            && drafted.iter().all(|ok| *ok)
            && texts(&d) == all
            && bodies(&io, &client, &ws) == ["Posted one", "Posted two"],
        json!({ "drafted": drafted, "texts": texts(&d) }),
    );

    j.step("the app quits, one file's lines move and two files go, and the app starts again");
    let mut shell = shell.relaunch(&io, &sandbox);
    let moved: String = std::iter::once("top one\ntop two\n".to_string())
        .chain(
            (1..=12)
                .filter(|n| *n != 6)
                .map(|n| format!("b line {n}\n")),
        )
        .collect();
    write(&worktree, B, &moved);
    for gone in [GONE, GONE_TOO] {
        std::fs::remove_file(worktree.join(gone)).expect("remove the file");
    }
    let opened = open_review(&mut shell, &ws);
    let (back, d) = shell.wait(SETTLE, |d| {
        texts(d) == all && painted(d, "review-compose:line:m:5")
    });
    j.guard(
        "the line, reply and edit drafts are back in their boxes, unsent",
        opened
            && back
            && placed(&d, "m", 5, "line:m:5")
            && painted(&d, &format!("review-compose:{reply}"))
            && painted(&d, &format!("review-compose:{edit}"))
            && bodies(&io, &client, &ws) == ["Posted one", "Posted two"],
        json!({ "texts": texts(&d) }),
    );
    let gone = ["On a file that goes", "On a second file that goes"]
        .map(|text| composer(&d, text).map(|c| c["gone"].clone()));
    j.guard(
        "the drafts on the files that left the review show above the diff",
        gone == [Some(json!(GONE)), Some(json!(GONE_TOO))]
            && above(&d, "line:m:1") == 2
            && painted(&d, "review-compose:line:m:1"),
        json!({ "gone": gone, "above": review(&d)["pane"]["above"] }),
    );
    let shown = show(&mut shell, B);
    let (settled, d) = shell.wait(SETTLE, |d| {
        composer(d, "On a line that moves").is_some_and(|c| c["key"] == "line:m:8")
    });
    let lost = composer(&d, "On a line that goes");
    j.guard(
        "a draft follows its line, and one whose line is gone stays near it and says so",
        shown
            && settled
            && placed(&d, "m", 8, "line:m:8")
            && placed(&d, "m", 6, "line:m:6")
            && painted(&d, "review-compose:line:m:8")
            && painted(&d, "review-compose:line:m:6")
            && composer(&d, "On a line that moves").is_some_and(|c| c["outdated"] == false)
            && lost.is_some_and(|c| c["outdated"] == true),
        json!({ "moved": composer(&d, "On a line that moves"), "lost": lost }),
    );

    j.step("another workstream's review has none of them, and going there and back keeps them");
    shell.chord("ws.review");
    let opened = open_review(&mut shell, &other);
    let elsewhere = composers(&shell.dump()).len();
    shell.chord("ws.review");
    let back = open_review(&mut shell, &ws);
    let d = shell.dump();
    j.guard(
        "the other review has no boxes, and this one still has all seven",
        opened && elsewhere == 0 && back && texts(&d) == all,
        json!({ "elsewhere": elsewhere, "texts": texts(&d) }),
    );

    j.step("submitting a round sends the posted comments and no draft");
    let picked = shell.click("review-submit")
        && shell
            .wait(SETTLE, |d| painted(d, "review-verdict:comment"))
            .0
        && shell.click("review-verdict:comment")
        && shell.click("review-submit-send");
    let (closed, d) = shell.wait(SETTLE, |d| {
        review(d)["submit"].is_null() && review(d)["unsent"] == 2
    });
    let after = read(&io, &client, &ws);
    j.guard(
        "round 1 is in with two comments, and the seven drafts stay",
        picked
            && closed
            && after.rounds.len() == 1
            && bodies(&io, &client, &ws) == ["Posted one", "Posted two"]
            && texts(&d) == all,
        json!({ "rounds": after.rounds.len(), "texts": texts(&d) }),
    );

    j.step("one draft is sent and two discarded; after a relaunch only the other four come back");
    let sent = shell.click("review-compose-send:line:m:5")
        && shell.wait(SETTLE, |d| composer(d, "On a line").is_none()).0;
    let discarded = [
        (reply.as_str(), "In reply"),
        ("line:m:1", "On a second file that goes"),
    ]
    .map(|(key, body)| {
        shell.click(&format!("review-compose-cancel:{key}"))
            && shell
                .wait(SETTLE, |d| painted(d, "review-discard-confirm"))
                .0
            && shell.click("review-discard-confirm")
            && shell.wait(SETTLE, |d| composer(d, body).is_none()).0
    });
    let mut shell = shell.relaunch(&io, &sandbox);
    let opened = open_review(&mut shell, &ws);
    let d = shell.dump();
    let left = [
        "On a file that goes",
        "On a line that goes",
        "On a line that moves",
        "Posted two edited",
    ];
    let server_has = bodies(&io, &client, &ws);
    j.guard(
        "the sent one is one comment, the discarded ones are nowhere, and the rest are still drafts",
        sent && discarded == [true; 2]
            && opened
            && texts(&d) == left
            && server_has == ["On a line", "Posted one", "Posted two"],
        json!({ "sent": sent, "discarded": discarded, "texts": texts(&d), "server": server_has }),
    );

    j.step("the app quits after the server took a comment but before it said so");
    let typed = draft(&mut shell, "diff-add:m:4", "line:m:4", "Cut off");
    shell.link().stalled.store(true, Relaxed);
    send(&mut shell);
    let (landed, _) = shell.wait(SETTLE, |d| {
        composer(d, "Cut off").is_some_and(|c| c["sending"] == true)
            && bodies(&io, &client, &ws).contains(&"Cut off".to_string())
    });
    let mut shell = shell.relaunch(&io, &sandbox);
    shell.link().stalled.store(false, Relaxed);
    let opened = open_review(&mut shell, &ws);
    let d = shell.dump();
    let copies = bodies(&io, &client, &ws);
    j.guard(
        "it comes back as the posted comment, not as a draft beside it",
        typed
            && landed
            && opened
            && texts(&d) == left
            && copies.iter().filter(|b| *b == "Cut off").count() == 1,
        json!({ "landed": landed, "texts": texts(&d) }),
    );

    j.step("lines above two drafts go while the app asks about discarding the first");
    let full = body("a", Some("a new 6"));
    let without = |gone: &[usize]| -> String {
        (full.lines().enumerate())
            .filter(|(i, _)| !gone.contains(&(i + 1)))
            .map(|(_, line)| format!("{line}\n"))
            .collect()
    };
    let at = |d: &Value, text: &str, key: &str| composer(d, text).is_some_and(|c| c["key"] == key);
    shell.chord("ws.review");
    let opened = open_review(&mut shell, &other);
    let typed = draft(&mut shell, "diff-add:m:5", "line:m:5", "Throw away")
        && draft(&mut shell, "diff-add:m:7", "line:m:7", "Keep me");
    let asked = shell.click("review-compose-cancel:line:m:5")
        && shell
            .wait(SETTLE, |d| painted(d, "review-discard-confirm"))
            .0;
    write(&elsewhere_tree, A, &without(&[1, 2]));
    let (moved, _) = shell.wait(SETTLE, |d| at(d, "Keep me", "line:m:5"));
    let confirmed = shell.click("review-discard-confirm");
    let (_, d) = shell.wait(SETTLE, |d| composers(d).len() == 1);
    j.guard(
        "Discard drops the draft it asked about, not the one now on its old line",
        opened && typed && asked && moved && confirmed && texts(&d) == ["Keep me"],
        json!({ "moved": moved, "texts": texts(&d) }),
    );

    j.step("of two drafts on neighbouring lines, the first one's line goes");
    write(&elsewhere_tree, A, &full);
    let (back, _) = shell.wait(SETTLE, |d| at(d, "Keep me", "line:m:7"));
    let typed = draft(&mut shell, "diff-add:m:6", "line:m:6", "Its line goes");
    write(&elsewhere_tree, A, &without(&[6]));
    let (_, d) = shell.wait(SETTLE, |d| at(d, "Keep me", "line:m:6"));
    let boxes: Vec<Value> = (composers(&d).iter())
        .map(|c| json!([c["key"], c["text"], c["outdated"]]))
        .collect();
    j.guard(
        "the second takes its line's new place, and only the first says its line is gone",
        back && typed
            && boxes
                == [
                    json!(["line:m:6", "Keep me", false]),
                    json!(["line:m:7", "Its line goes", true]),
                ],
        json!({ "boxes": boxes }),
    );

    j.step("a comment lands but its reply is lost, its line moves, and the app starts again");
    write(&elsewhere_tree, A, &full);
    shell.wait(SETTLE, |d| at(d, "Keep me", "line:m:7"));
    let typed = draft(&mut shell, "diff-add:m:9", "line:m:9", "Sent once");
    shell.link().stalled.store(true, Relaxed);
    send(&mut shell);
    let (landed, _) = shell.wait(SETTLE, |_| {
        bodies(&io, &client, &other).contains(&"Sent once".to_string())
    });
    shell.link().cut(true);
    let (failed, _) = shell.wait(SETTLE, |d| {
        composer(d, "Sent once").is_some_and(|c| c["sending"] == false && !c["error"].is_null())
    });
    write(&elsewhere_tree, A, &format!("top one\ntop two\n{full}"));
    shell.link().stalled.store(false, Relaxed);
    shell.link().cut(false);
    let (moved, _) = shell.wait(SETTLE, |d| at(d, "Sent once", "line:m:11"));
    let mut shell = shell.relaunch(&io, &sandbox);
    let opened = open_review(&mut shell, &other);
    let d = shell.dump();
    let on_server = bodies(&io, &client, &other);
    j.guard(
        "it comes back as the posted comment, not as a draft on the new line",
        typed
            && landed
            && failed
            && moved
            && opened
            && texts(&d) == ["Its line goes", "Keep me"]
            && on_server == ["Sent once"],
        json!({ "landed": landed, "failed": failed, "moved": moved, "texts": texts(&d), "server": on_server }),
    );

    j.step("a failed draft on a changed line at the same number as an identical posted comment survives relaunch");
    write(&elsewhere_tree, A, &body("a", Some("first anchor")));
    shell.wait(SETTLE, |d| shows(d, A));
    let posted_same = draft(&mut shell, "diff-add:m:6", "line:m:6", "Same body");
    send(&mut shell);
    let (posted_ok, _) = shell.wait(SETTLE, |d| composer(d, "Same body").is_none());
    write(&elsewhere_tree, A, &body("a", Some("second anchor")));
    let _ = shell.wait(SETTLE, |d| {
        review(d)["pane"]["diff"]["painted"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r.to_string().contains("second anchor")))
    });
    let drafted_same = draft(&mut shell, "diff-add:m:6", "line:m:6", "Same body");
    shell.link().cut(true);
    send(&mut shell);
    let (failed_same, _) = shell.wait(SETTLE, |d| {
        composer(d, "Same body").is_some_and(|c| c["sending"] == false && !c["error"].is_null())
    });
    shell.link().cut(false);
    let mut shell = shell.relaunch(&io, &sandbox);
    let opened = open_review(&mut shell, &other);
    let (kept_same, d) = shell.wait(SETTLE, |d| composer(d, "Same body").is_some());
    j.guard(
        "the failed draft is kept because its anchor text differs from the posted comment on that line",
        posted_same && posted_ok && drafted_same && failed_same && opened && kept_same,
        json!({ "texts": texts(&d) }),
    );

    j.step("the submit box summary survives relaunch and clears once submitted");
    let opened_submit =
        shell.click("review-submit") && shell.wait(SETTLE, |d| painted(d, "review-summary")).0;
    shell.type_text("Hold for follow-up");
    let (typed_summary, _) = shell.wait(SETTLE, |d| {
        review(d)["submit"]["summary"] == "Hold for follow-up"
    });
    let mut shell = shell.relaunch(&io, &sandbox);
    let opened = open_review(&mut shell, &other);
    let reopened_submit = shell.click("review-submit")
        && shell
            .wait(SETTLE, |d| {
                review(d)["submit"]["summary"] == "Hold for follow-up"
            })
            .0;
    let submitted = shell.click("review-verdict:comment")
        && shell.click("review-submit-send")
        && shell.wait(SETTLE, |d| review(d)["submit"].is_null()).0;
    let mut shell = shell.relaunch(&io, &sandbox);
    let opened_after = open_review(&mut shell, &other);
    let cleared_submit = shell.click("review-submit")
        && shell
            .wait(SETTLE, |d| review(d)["submit"]["summary"] == "")
            .0;
    shell.click("review-submit-cancel");
    j.guard(
        "the summary text returns in the submit box after relaunch and is cleared after submit",
        opened_submit
            && typed_summary
            && opened
            && reopened_submit
            && submitted
            && opened_after
            && cleared_submit,
        json!({ "restored": reopened_submit, "cleared": cleared_submit }),
    );

    j.step("a kill right after sending a draft does not offer that draft again");
    let typed_fast = draft(&mut shell, "diff-add:m:3", "line:m:3", "Sent before kill");
    send(&mut shell);
    let (sent_fast, _) = shell.wait(SETTLE, |d| composer(d, "Sent before kill").is_none());
    let mut shell = shell.reopen(&io, &sandbox);
    let opened = open_review(&mut shell, &other);
    let d = shell.dump();
    j.guard(
        "reopening without quit handlers does not bring back the draft that just sent",
        typed_fast && sent_fast && opened && composer(&d, "Sent before kill").is_none(),
        json!({ "texts": texts(&d) }),
    );

    j.step("another client restoring a workstream preserves its draft, and deleting another prunes only the deleted one on relaunch");
    let victim_view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Victim"));
    let (victim, victim_wt) = (
        text(&victim_view, "/item/id"),
        PathBuf::from(text(&victim_view, "/item/worktreePath")),
    );
    write(&victim_wt, A, &body("a", Some("victim edit")));
    if !review(&shell.dump()).is_null() {
        shell.chord("ws.review");
        let _ = shell.wait(SETTLE, |d| review(d).is_null());
    }
    let opened_victim = open_review(&mut shell, &victim);
    let drafted_victim = draft(&mut shell, "diff-add:m:6", "line:m:6", "Victim draft");
    let drafts_file = shell.config_dir.join("native-review-drafts.json");
    let (saved_both, _) = shell.wait(SETTLE, |_| {
        std::fs::read_to_string(&drafts_file)
            .is_ok_and(|raw| raw.contains(&other) && raw.contains(&victim))
    });
    io.handle()
        .block_on(client.archive_workstream(other.clone(), true))
        .expect("archive X");
    io.handle()
        .block_on(client.archive_workstream(victim.clone(), true))
        .expect("archive Y");
    let (both_archived, _) = shell.wait(SETTLE, |d| {
        d["shell"]["archived"].as_array().is_some_and(|list| {
            list.iter().any(|w| w == &other) && list.iter().any(|w| w == &victim)
        })
    });
    let second_client = server.client();
    io.handle()
        .block_on(second_client.restore_workstream(other.clone(), None))
        .expect("second client restores X");
    let (restored_visible, _) = shell.wait(SETTLE, |d| {
        d["lists"]["workstreams"]
            .as_array()
            .is_some_and(|list| list.iter().any(|w| w["key"] == json!(other)))
    });
    io.handle()
        .block_on(client.delete_archived_workstream(victim.clone()))
        .expect("A deletes Y");
    let kept_before_relaunch = std::fs::read_to_string(&drafts_file)
        .map(|raw| raw.contains(&other))
        .unwrap_or(false);
    let mut shell = shell.relaunch(&io, &sandbox);
    let (victim_pruned, _) = shell.wait(SETTLE, |_| {
        std::fs::read_to_string(&drafts_file)
            .map(|raw| !raw.contains(&victim))
            .unwrap_or(false)
    });
    let kept_after_relaunch = std::fs::read_to_string(&drafts_file)
        .map(|raw| raw.contains(&other))
        .unwrap_or(false);
    let opened_restored = open_review(&mut shell, &other);
    let (draft_returned, _) = shell.wait(SETTLE, |d| composer(d, "Same body").is_some());
    j.guard(
        "restore updates the other window, X's draft survives, and Y's draft is pruned on relaunch",
        opened_victim
            && drafted_victim
            && saved_both
            && both_archived
            && restored_visible
            && kept_before_relaunch
            && victim_pruned
            && kept_after_relaunch
            && opened_restored
            && draft_returned,
        json!({
            "savedBoth": saved_both,
            "bothArchived": both_archived,
            "restoredVisible": restored_visible,
            "keptBeforeRelaunch": kept_before_relaunch,
            "victimPruned": victim_pruned,
            "keptAfterRelaunch": kept_after_relaunch,
            "returnedOnRestore": draft_returned,
        }),
    );

    j.step("damaged review and chat draft files are set aside instead of silently replaced");
    let shell = shell.reopen_after(&io, &sandbox, |dir| {
        std::fs::write(dir.join("native-review-drafts.json"), "{damaged review")
            .expect("damage review drafts");
        std::fs::write(dir.join("native-drafts.json"), "{damaged chat")
            .expect("damage chat drafts");
    });
    let aside_review =
        std::fs::read_to_string(shell.config_dir.join("native-review-drafts.damaged.json")).ok();
    let aside_chat =
        std::fs::read_to_string(shell.config_dir.join("native-drafts.damaged.json")).ok();
    j.guard(
        "both damaged draft files are moved aside with their contents intact",
        aside_review.as_deref() == Some("{damaged review")
            && aside_chat.as_deref() == Some("{damaged chat"),
        json!({ "reviewAside": aside_review, "chatAside": aside_chat }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
