use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::set_level;
use hyprlayer_e2e::desktop::{Shell, notified, notified_since, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::leads::{arrives, count, import, lead_mcp, message_lead, parsed};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, goal_stub, json, text};

const SENT_BACK: &str = "orders-api sent work back to storefront";
const SETTLE: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(2);

fn reviews(dump: &Value) -> &Value {
    &dump["shell"]["leadReviews"]
}

fn asks(dump: &Value) -> Vec<String> {
    (reviews(dump)["items"].as_array().into_iter().flatten())
        .map(|item| text(item, "/ask"))
        .collect()
}

fn with_others(dump: &Value) -> &Value {
    &dump["shell"]["lead"]["withOthers"]
}

fn lines(dump: &Value) -> Vec<String> {
    (with_others(dump)["threads"]
        .as_array()
        .into_iter()
        .flatten())
    .map(|thread| format!("{}: {}", text(thread, "/subject"), text(thread, "/line")))
    .collect()
}

fn messages(dump: &Value) -> Vec<String> {
    (with_others(dump)["messages"]
        .as_array()
        .into_iter()
        .flatten())
    .filter_map(|line| line.as_str().map(str::to_string))
    .collect()
}

fn incoming(dump: &Value) -> Vec<String> {
    (dump["shell"]["lead"]["chat"]
        .as_array()
        .into_iter()
        .flatten())
    .filter_map(|row| row["incoming"]["body"].as_str().map(str::to_string))
    .collect()
}

fn sent_lines(dump: &Value) -> Vec<String> {
    (dump["shell"]["lead"]["chat"]
        .as_array()
        .into_iter()
        .flatten())
    .filter(|row| row["kind"] == "sent")
    .map(|row| text(row, "/text"))
    .collect()
}

fn call(tool: &str, input: &Value, answer: Result<&Value, &str>) -> [String; 2] {
    let id = format!("toolu-{}", uuid::Uuid::new_v4());
    let used = json!({ "type": "tool_use", "id": id, "name": format!("mcp__hyprlayer__{tool}"), "input": input });
    let result = json!({
        "type": "tool_result",
        "tool_use_id": id,
        "is_error": answer.is_err(),
        "content": answer.map_or_else(str::to_string, Value::to_string),
    });
    let line = |kind: &str, role: &str, content: Value| {
        json!({ "type": kind, "message": { "role": role, "content": [content] }, "session_id": "{sid}" }).to_string()
    };
    [
        line("assistant", "assistant", used),
        line("user", "user", result),
    ]
}

fn question(dump: &Value) -> Vec<String> {
    (dump["painted"].as_array().into_iter().flatten())
        .filter_map(|id| id.as_str())
        .filter(|id| id.starts_with("question:"))
        .map(str::to_string)
        .collect()
}

fn activity(dump: &Value, workstream: &str) -> Value {
    dump["shell"]["rowActivity"][workstream].clone()
}

const ASKED_TEXT: &str = "<notes>\n  <item>One</item>\n</notes>\n\nPlease add `GET /v1/orders`.";
const ASKED: &str = "Asks for <notes> & tags export. <!-- And a key. -->";

#[test]
fn gpui_lead_reviews() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_lead_reviews", &sandbox);
    let shop_repo = sandbox.fixture_repo("storefront", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let c = server.client();
    let (shop, orders, asker, maker, mut a, mut b) = io.handle().block_on(async {
        let shop = onboard_and_import(&mut j, &c, &sandbox, &shop_repo).await;
        let orders = import(&mut j, &c, &sandbox, "orders-api").await;
        set_level(&mut j, &c, AgentControlLevel::Full).await;
        let asker = message_lead(&mut j, &c, &shop).await;
        let maker = message_lead(&mut j, &c, &orders).await;
        j.alias(&asker, "$SHOP_LEAD");
        j.alias(&maker, "$ORDERS_LEAD");
        let a = lead_mcp(&mut j, &sandbox, &asker, "$SHOP_TOKEN", "").await;
        let b = lead_mcp(&mut j, &sandbox, &maker, "$ORDERS_TOKEN", "").await;
        (shop, orders, asker, maker, a, b)
    });
    let leads = io.handle().block_on(c.list_leads()).expect("list_leads");
    let shop_ws = (leads.iter().find(|l| l.project_path == shop))
        .and_then(|l| l.workstream_id.clone())
        .expect("the Lead's workstream");
    j.alias(&shop_ws, "$SHOP_WORKSTREAM");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 940.0);

    j.step("a message waiting for the user shows in whichever project is open");
    let row = format!("projects:{orders}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (docked, d) = shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    let quiet = !painted(&d, "lead-reviews") && !painted(&d, "lead-review-card");
    let first = parsed(&io.handle().block_on(a.call(
        "message_lead",
        json!({
            "project": "orders-api",
            "summary": ASKED,
            "text": ASKED_TEXT,
        }),
    )));
    let (first_id, thread) = (text(&first, "/id"), text(&first, "/threadId"));
    j.alias(&first_id, "$FIRST");
    j.alias(&thread, "$THREAD");
    let (shown, d) = shell.wait(SETTLE, |d| {
        painted(d, "lead-reviews") && painted(d, "lead-review-card")
    });
    let (button, open_in) = (shell.bounds_of("lead-reviews"), shell.bounds_of("open-in"));
    let clear = (shell
        .bounds_of("lead-review-card")
        .zip(shell.bounds_of("lead-dock")))
    .is_some_and(|(card, dock)| card.bottom() <= dock.top());
    j.guard(
        "nothing shows until one waits; then the button sits left of Open and the card is clear of the dock",
        docked && quiet && shown && clear
            && button.zip(open_in).is_none_or(|(b, o)| b.right() <= o.left()),
        json!({ "quietBefore": quiet, "asks": asks(&d), "clearOfDock": clear }),
    );
    let written = reviews(&d)["reads"][&first_id]["summary"].clone();
    j.guard(
        "the card shows every word of the message, tags and comments too",
        written == ASKED,
        json!({ "reads": written }),
    );
    j.guard(
        "the asking project's Lead row needs the user",
        activity(&d, &shop_ws) == json!("needs-you"),
        json!({ "row": activity(&d, &shop_ws) }),
    );

    j.step("hiding the card answers nothing, and the next message brings it back");
    let hidden = shell.click("lead-review-card:hide");
    let (gone, d) = shell.wait(SETTLE, |d| !painted(d, "lead-review-card"));
    let unsent = io.handle().block_on(async {
        tokio::time::sleep(QUIET).await;
        let waiting = c.list_lead_reviews().await.expect("list_lead_reviews");
        waiting.len() == 1 && count(&c, &maker, &first_id).await == 0
    });
    j.guard(
        "the × hides only the card: the message still waits, unsent, behind the button",
        hidden && gone && unsent && painted(&d, "lead-reviews")
            && activity(&d, &shop_ws) == json!("needs-you"),
        json!({ "cardGone": gone, "stillWaiting": unsent, "asks": asks(&d), "row": activity(&d, &shop_ws) }),
    );
    let second = parsed(&io.handle().block_on(a.call(
        "message_lead",
        json!({ "thread_id": thread, "summary": "Can you deploy it tonight?", "risks": ["release"] }),
    )));
    let second_id = text(&second, "/id");
    j.alias(&second_id, "$SECOND");
    let (back, d) = shell.wait(SETTLE, |d| {
        painted(d, "lead-review-card") && reviews(d)["card"] == json!(second_id)
    });
    let on_card = reviews(&d)["card"].clone();
    let card = shell.bounds_of("lead-review-card").expect("the card");
    shell.click_at(gpui::point(
        card.left() + gpui::px(40.0),
        card.top() + gpui::px(5.0),
    ));
    let typed = shell.key("escape");
    let (escaped, d) = shell.wait(SETTLE, |d| !painted(d, "lead-review-card"));
    j.guard(
        "a new one brings the card back, and Escape hides it once it has focus",
        back && typed && escaped && asks(&d).len() == 2,
        json!({ "card": on_card, "hiddenByEscape": escaped, "asks": asks(&d) }),
    );

    j.step("the list holds both, with the full text and the decision on each");
    let opened = shell.click("lead-reviews");
    shell.wait(SETTLE, |d| painted(d, "lead-reviews:panel"));
    let full = shell.click(&format!("lead-review:{first_id}:full"));
    let allow = shell.click(&format!("lead-review:{first_id}:allow"));
    let d = shell.dump();
    let written = reviews(&d)["reads"][&first_id]["text"].clone();
    j.guard(
        "the full text shows a block of tags as its lines were written",
        written == "<notes>\n  <item>One</item>\n</notes>\nPlease add GET /v1/orders.",
        json!({ "reads": written }),
    );
    let only_first = painted(&d, &format!("lead-review:{first_id}:allow"))
        && !painted(&d, &format!("lead-review:{second_id}:allow"));
    j.guard(
        "only an ordinary message offers to allow the rest of its thread",
        opened && full && allow && only_first,
        json!({ "items": reviews(&d)["items"] }),
    );
    let declined = shell.click(&format!("lead-review:{second_id}:decline"));
    shell.wait(SETTLE, |d| asks(d).len() == 1);
    let sent = shell.click(&format!("lead-review:{first_id}:send"));
    let (empty, d) = shell.wait(SETTLE, |d| {
        asks(d).is_empty() && !painted(d, "lead-reviews") && activity(d, &shop_ws) != "needs-you"
    });
    let (heard, kept) = io.handle().block_on(async {
        (
            arrives(&c, &maker, &first_id, SETTLE).await,
            count(&c, &maker, &second_id).await == 0,
        )
    });
    j.guard(
        "Send sends the one, Decline keeps the other back, and nothing is left to review",
        declined && sent && empty && heard && kept,
        json!({ "sent": heard, "declinedUnsent": kept, "open": reviews(&d)["open"] }),
    );

    j.step("work sent back opens from its notification, and once approved it joins the queue");
    let work = parsed(&io.handle().block_on(a.call(
        "hand_over",
        json!({
            "thread_id": thread,
            "title": "Merge the order totals",
            "summary": "Merge the totals into one column.",
        }),
    )));
    let work_id = text(&work, "/id");
    j.alias(&work_id, "$WORK");
    shell.wait(SETTLE, |d| painted(d, "lead-review-card"));
    shell.click(&format!("lead-review:{work_id}:send"));
    io.handle().block_on(async {
        arrives(&c, &maker, &work_id, SETTLE).await;
        b.call(
            "update_handover",
            json!({ "id": work_id, "update": "needs_user", "reason": "It drops `legacy_total`." }),
        )
        .await
    });
    let (returned, d) = shell.wait(SETTLE, |d| asks(d) == ["Sent back by orders-api"]);
    let ask = asks(&d);
    shell.set_active(false);
    let returned = returned
        && shell
            .wait(SETTLE, |d| {
                notified(d)
                    .iter()
                    .any(|(title, _)| title.ends_with(SENT_BACK))
            })
            .0;
    let target = shell.click_notification(SENT_BACK);
    let (listed, d) = shell.wait(SETTLE, |d| painted(d, "lead-reviews:panel"));
    j.guard(
        "clicking the notification opens the asking project and its review",
        returned && listed && shell.is_active() && d["shell"]["route"]["project"] == json!(shop),
        json!({ "ask": ask, "listOpen": reviews(&d)["open"], "target": target }),
    );
    shell.click(&format!("lead-review:{work_id}:send"));
    shell.wait(SETTLE, |d| asks(d).is_empty());
    let ignored = shell.click_dismisses(SENT_BACK);
    shell.set_active(true);
    j.guard(
        "clicked again once it is decided, the notification changes nothing",
        ignored,
        json!({ "ignored": ignored }),
    );
    let accepted = io.handle().block_on(async {
        arrives(&c, &maker, "The user approved", SETTLE).await;
        parsed(
            &b.call(
                "update_handover",
                json!({ "id": work_id, "update": "accepted" }),
            )
            .await,
        )
    });
    let queued = io
        .handle()
        .block_on(c.list_lead_queue(orders.clone()))
        .expect("list_lead_queue");
    let marking = format!(
        "lead-queue-from:{}",
        queued.first().map(|i| i.id.as_str()).unwrap_or_default()
    );
    if let Some(item) = queued.first() {
        j.alias(&item.id, "$ITEM");
    }
    shell.click(&row);
    shell.wait(SETTLE, |d| painted(d, "lead-dock-expand"));
    shell.click("lead-dock-expand");
    let (marked, _) = shell.wait(SETTLE, |d| painted(d, &marking));
    let (_, d) = shell.wait(SETTLE, |d| !incoming(d).is_empty());
    let cards = incoming(&d);
    j.guard(
        "the accepted work is in the other project's queue, marked with who asked",
        accepted["handover"]["state"] == json!("accepted") && marked,
        json!({ "state": accepted["handover"]["state"], "marked": marked }),
    );
    j.guard(
        "that Lead's chat shows what was written to it, and none of what is meant for the agent",
        cards
            .iter()
            .any(|card| card == "Merge the order totals\nMerge the totals into one column.")
            && !cards.iter().any(|card| {
                [
                    "For the agent",
                    "update_handover",
                    "message_lead",
                    thread.as_str(),
                    work_id.as_str(),
                ]
                .iter()
                .any(|agents| card.contains(agents))
            }),
        json!({ "cards": cards }),
    );

    j.step(
        "the thread reads in order beside the Lead panel, and its switch turns the allowance off",
    );
    shell.click(&format!("projects:{shop}"));
    let lead_row = format!("projects-lead:{shop}");
    shell.wait(SETTLE, |d| painted(d, &lead_row));
    shell.click(&lead_row);
    shell.wait(SETTLE, |d| painted(d, "lead-dock-expand"));
    shell.click("lead-dock-expand");
    let thread_row = format!("lead-thread-row:{thread}");
    let (listed, d) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == json!("open") && painted(d, &thread_row)
    });
    let line = lines(&d);
    let pressed = shell.click(&thread_row);
    let (read, d) = shell.wait(SETTLE, |d| messages(d).len() > 6);
    j.guard(
        "the panel lists the thread, and opening it shows every message and what became of the work",
        listed && pressed && read,
        json!({ "row": line, "pressed": pressed, "messages": messages(&d) }),
    );
    shell.click("lead-thread:allow");
    let (off, d) = shell.wait(SETTLE, |d| {
        lines(d).iter().all(|line| !line.ends_with("allowed"))
    });
    j.guard(
        "the switch takes the allowance back",
        off,
        json!({ "row": lines(&d) }),
    );

    j.step("the Lead's question posts while a thread covers its chat, and the click shows the question");
    shell.set_active(true);
    let from = notified(&shell.dump()).len();
    goal_stub::control_for(&sandbox, &asker, "ask-question", "");
    let asked = io
        .handle()
        .block_on(c.send_user_message(
            asker.clone(),
            "E2E_COVERED".into(),
            vec![],
            None,
            None,
            None,
        ))
        .is_ok();
    shell.wait(SETTLE, |d| notified(d).len() > from);
    // WHY: a second notice for the same ask would trail the first.
    shell.wait(Duration::from_secs(2), |_| false);
    let d = shell.dump();
    let posted = notified_since(&d, from);
    let covered = !with_others(&d)["reading"].is_null();
    goal_stub::clear_for(&sandbox, &asker, "ask-question");
    shell.click_notification("Lead has a question");
    let (shown, d) = shell.wait(SETTLE, |d| {
        with_others(d)["reading"].is_null() && !question(d).is_empty()
    });
    let option = (question(&d).into_iter())
        .find(|id| id.ends_with(":option:0"))
        .unwrap_or_default();
    shell.click(&option);
    shell.click(&option.replace("option:0", "submit"));
    let (answered, _) = shell.wait(SETTLE, |d| question(d).is_empty());
    let from = notified(&shell.dump()).len();
    goal_stub::control_for(&sandbox, &asker, "ask-question", "");
    let _ = io.handle().block_on(c.send_user_message(
        asker.clone(),
        "E2E_IN_VIEW".into(),
        vec![],
        None,
        None,
        None,
    ));
    let (in_view, d) = shell.wait(SETTLE, |d| !question(d).is_empty());
    shell.wait(Duration::from_secs(3), |_| false);
    let quiet = notified_since(&shell.dump(), from);
    goal_stub::clear_for(&sandbox, &asker, "ask-question");
    let option = (question(&d).into_iter())
        .find(|id| id.ends_with(":option:0"))
        .unwrap_or_default();
    shell.click(&option);
    shell.click(&option.replace("option:0", "submit"));
    shell.wait(SETTLE, |d| question(d).is_empty());
    j.guard(
        "covered by the thread it posts once and the click uncovers it; in view it posts nothing",
        asked
            && covered
            && posted == [("storefront Lead has a question".to_string(), "Ship it?".to_string())]
            && shown
            && answered
            && in_view
            && quiet.is_empty(),
        json!({ "posted": posted, "covered": covered, "shown": shown, "answered": answered, "inView": quiet }),
    );
    shell.wait(SETTLE, |d| painted(d, &thread_row));
    shell.click(&thread_row);
    shell.wait(SETTLE, |d| !with_others(d)["reading"].is_null());
    let third = parsed(&io.handle().block_on(a.call(
        "message_lead",
        json!({ "thread_id": thread, "summary": "Can `limit` go up to 200?" }),
    )));
    let third_id = text(&third, "/id");
    j.alias(&third_id, "$THIRD");
    let in_place = format!("lead-thread-message:{third_id}");
    let (waits, d) = shell.wait(SETTLE, |d| painted(d, &in_place));
    let no_card = !painted(&d, "lead-review-card");
    let line = lines(&d);
    shell.click(&format!("lead-review:{third_id}:send"));
    let read = io.handle().block_on(arrives(&c, &maker, &third_id, SETTLE));
    j.guard(
        "the next message waits in its place in the thread, without a second card, and is sent from there",
        waits && no_card && read && line == ["Merge the order totals: waiting for you"],
        json!({ "row": line, "cardToo": !no_card, "sent": read }),
    );
    shell.click("lead-thread:back");
    let (chat, _) = shell.wait(SETTLE, |d| with_others(d)["reading"].is_null());
    j.guard("the arrow goes back to the Lead's chat", chat, json!({}));

    j.step("the sending Lead's chat says what became of each message");
    let fourth = json!({ "project": "orders-api", "summary": "Can it skip refunds?" });
    let fourth = parsed(&io.handle().block_on(a.call("message_lead", fourth)));
    let fourth_id = text(&fourth, "/id");
    j.alias(&fourth_id, "$FOURTH");
    let project = json!({ "project": "orders-api", "summary": "E2E_SENT" });
    let reply = json!({ "thread_id": thread, "summary": "E2E_REPLY" });
    let handed = json!({ "project": "orders-api", "title": "E2E_TITLE", "summary": "E2E_WORK" });
    let calls = [
        call("message_lead", &project, Ok(&first)),
        call("message_lead", &reply, Ok(&second)),
        call("hand_over", &handed, Ok(&work)),
        call("message_lead", &project, Ok(&fourth)),
        call(
            "message_lead",
            &project,
            Err(
                "agent_control_denied: agent control refused this: that project has no Lead to message\nCall list_leads to see who has one.",
            ),
        ),
    ];
    goal_stub::control_for(&sandbox, &asker, "script", &calls.concat().join("\n"));
    io.handle().block_on(message_lead(&mut j, &c, &shop));
    let waiting = "Message to orders-api · waiting for approval";
    let (told, d) = shell.wait(SETTLE, |d| {
        sent_lines(d).len() == 5 && sent_lines(d).get(3).is_some_and(|line| line == waiting)
    });
    let before = sent_lines(&d);
    std::fs::remove_file(
        sandbox
            .root
            .join("goal-control")
            .join(&asker)
            .join("script"),
    )
    .expect("clear the script");
    shell.click(&format!("lead-review:{fourth_id}:decline"));
    let declined = "Message to orders-api · not sent · you declined it";
    let (after, _) = shell.wait(SETTLE, |d| {
        sent_lines(d).get(3).is_some_and(|line| line == declined)
    });
    j.guard(
        "each is a Message to line: sent, not sent and why, or waiting until the user decides",
        told && after
            && before
                == [
                    "Message to orders-api · sent",
                    declined,
                    "Message to orders-api · sent",
                    waiting,
                    "Message to orders-api · not sent · that project has no Lead to message",
                ],
        json!({ "lines": before, "followsTheDecision": after }),
    );

    j.step("in a narrow window and at the largest zoom, the card covers neither the composer nor an ask");
    goal_stub::control_for(&sandbox, &asker, "ask-question", "");
    io.handle().block_on(async {
        message_lead(&mut j, &c, &shop).await;
        let last = json!({ "thread_id": thread, "summary": "Can it sort by total too?" });
        b.call("message_lead", last).await
    });
    shell.wait(SETTLE, |d| !question(d).is_empty() && asks(d).len() == 1);
    let mut fits = Vec::new();
    for (name, zoomed) in [("1180 wide", false), ("1180 wide, largest zoom", true)] {
        shell.resize(1180.0, 760.0);
        if zoomed {
            for _ in 0..9 {
                shell.chord("view.zoomIn");
            }
        }
        shell.wait(QUIET, |_| false);
        let d = shell.dump();
        let card = shell.bounds_of("lead-review-card");
        let ask = (question(&d).first()).and_then(|id| shell.bounds_of(id));
        let composer = shell.bounds_of("composer:send");
        let apart = [ask, composer]
            .into_iter()
            .flatten()
            .all(|other| !card.is_some_and(|card| card.intersects(&other)));
        fits.push(json!({
            "window": name,
            "askShown": ask.is_some(),
            "cardShown": card.is_some(),
            "button": painted(&d, "lead-reviews"),
            "apart": apart,
        }));
    }
    j.guard(
        "it moves above them, or stays behind its button when there is no room",
        fits.iter().all(|fit| {
            fit["askShown"] == json!(true)
                && fit["button"] == json!(true)
                && fit["apart"] == json!(true)
        }),
        json!({ "fits": fits }),
    );

    shell.chord("view.zoomReset");
    shell.resize(1440.0, 940.0);

    j.step("Lead panel sections collapse across restarts and keep showing a waiting request");
    if painted(&shell.dump(), "lead-review-card:hide") {
        shell.click("lead-review-card:hide");
    }
    let waiting_seq = io
        .handle()
        .block_on(c.get_lead_thread(thread.clone()))
        .expect("get waiting thread")
        .brief
        .last_seq;
    let waiting_clear_refused = io
        .handle()
        .block_on(c.clear_lead_thread(thread.clone(), waiting_seq))
        .err()
        .is_some_and(|e| e.message.contains("waiting for you"));
    let waiting_no_x = !painted(&shell.dump(), &format!("lead-thread-clear:{thread}"));
    shell.click("lead-panel-threads-toggle");
    shell.click("lead-panel-queue-toggle");
    shell.click("lead-panel-stats-toggle");
    let (collapsed, d_col) = shell.wait(SETTLE, |d| {
        !painted(d, &thread_row)
            && painted(d, "lead-panel-threads-waiting")
            && d["shell"]["lead"]["collapsedSections"] == json!(["queue", "stats", "threads"])
    });
    let mut shell = shell.reopen(&io, &sandbox);
    shell.resize(1440.0, 940.0);
    let shop_rail = format!("projects:{shop}");
    shell.wait(SETTLE, |d| painted(d, &shop_rail));
    shell.click(&shop_rail);
    shell.wait(SETTLE, |d| painted(d, "lead-dock-expand"));
    shell.click("lead-dock-expand");
    let (reopened_collapsed, d_reopen) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == json!("open")
            && painted(d, "lead-panel-threads-waiting")
            && !painted(d, &thread_row)
            && d["shell"]["lead"]["collapsedSections"] == json!(["queue", "stats", "threads"])
    });
    shell.click("lead-panel-threads-toggle");
    let (expanded_again, _) = shell.wait(SETTLE, |d| {
        painted(d, &thread_row) && !painted(d, "lead-panel-threads-waiting")
    });
    j.guard(
        "a waiting thread refuses clear, collapsing hides rows while showing the waiting marker, and the collapsed state survives a restart",
        waiting_clear_refused
            && waiting_no_x
            && collapsed
            && reopened_collapsed
            && expanded_again,
        json!({
            "waitingRefused": waiting_clear_refused,
            "waitingNoX": waiting_no_x,
            "collapsed": d_col["shell"]["lead"]["collapsedSections"],
            "reopenedCollapsed": d_reopen["shell"]["lead"]["collapsedSections"],
            "expandedAgain": expanded_again,
        }),
    );

    j.step("clearing a settled thread hides it, keeps its allowance and history, and a new message either way brings it back");
    let (clearable, in_flight, ho_id) = io.handle().block_on(async {
        let first = parsed(
            &a.call(
                "message_lead",
                json!({
                    "project": "orders-api",
                    "summary": "Check batch export limits",
                    "text": "What is the max batch size?",
                }),
            )
            .await,
        );
        let clearable_id = text(&first, "/threadId");
        let first_msg = text(&first, "/id");
        c.decide_lead_review(
            first_msg.clone(),
            hyprlayer_core::models::LeadReviewDecision::ApproveThread,
            None,
        )
        .await
        .expect("approve clearable thread");
        arrives(&c, &maker, &first_msg, SETTLE).await;

        let ho = parsed(
            &a.call(
                "hand_over",
                json!({
                    "project": "orders-api",
                    "title": "Backfill order currencies",
                    "summary": "Populate currency on legacy rows.",
                }),
            )
            .await,
        );
        let ho_id = text(&ho, "/id");
        let ho_thread = text(&ho, "/threadId");
        c.decide_lead_review(
            ho_id.clone(),
            hyprlayer_core::models::LeadReviewDecision::Approve,
            None,
        )
        .await
        .expect("approve handover");
        arrives(&c, &maker, &ho_id, SETTLE).await;
        b.call(
            "update_handover",
            json!({ "id": ho_id, "update": "accepted" }),
        )
        .await;
        (clearable_id, ho_thread, ho_id)
    });
    j.alias(&clearable, "$CLEARABLE");
    j.alias(&in_flight, "$IN_FLIGHT");
    let clearable_row = format!("lead-thread-row:{clearable}");
    let clearable_btn = format!("lead-thread-clear:{clearable}");
    let in_flight_row = format!("lead-thread-row:{in_flight}");
    let in_flight_btn = format!("lead-thread-clear:{in_flight}");
    let (both_shown, d_both) = shell.wait(SETTLE, |d| {
        painted(d, &clearable_row) && painted(d, &clearable_btn) && painted(d, &in_flight_row)
    });
    let in_flight_no_x = !painted(&d_both, &in_flight_btn);
    let in_flight_seq = io
        .handle()
        .block_on(c.get_lead_thread(in_flight.clone()))
        .expect("get in_flight thread")
        .brief
        .last_seq;
    let in_flight_refused = io
        .handle()
        .block_on(c.clear_lead_thread(in_flight.clone(), in_flight_seq))
        .err()
        .is_some_and(|e| e.message.contains("handover in progress"));
    let (earlier_blocked_seq, earlier_blocked_latest_declined) = io.handle().block_on(async {
        b.call(
            "update_handover",
            json!({ "id": ho_id, "update": "blocked", "reason": "Need currency table" }),
        )
        .await;
        let ho2 = parsed(
            &a.call(
                "hand_over",
                json!({
                    "thread_id": in_flight,
                    "title": "Follow-up currency cleanup",
                    "summary": "Drop old currency column.",
                }),
            )
            .await,
        );
        let ho2_id = text(&ho2, "/id");
        c.decide_lead_review(
            ho2_id.clone(),
            hyprlayer_core::models::LeadReviewDecision::Approve,
            None,
        )
        .await
        .expect("approve second handover");
        arrives(&c, &maker, &ho2_id, SETTLE).await;
        b.call(
            "update_handover",
            json!({ "id": ho2_id, "update": "declined", "reason": "Not needed yet" }),
        )
        .await;
        let fetched = c
            .get_lead_thread(in_flight.clone())
            .await
            .expect("get blocked thread");
        (
            fetched.brief.last_seq,
            fetched.brief.handover == Some(hyprlayer_core::models::LeadHandoverState::Declined)
                && fetched.brief.active_handover,
        )
    });
    let (blocked_ui_refreshed, d_blocked) = shell.wait(SETTLE, |d| {
        lines(d)
            .iter()
            .any(|line| line.starts_with("Backfill order currencies: declined"))
    });
    let earlier_blocked_no_x = !painted(&d_blocked, &in_flight_btn);
    let earlier_blocked_refused = io
        .handle()
        .block_on(c.clear_lead_thread(in_flight.clone(), earlier_blocked_seq))
        .err()
        .is_some_and(|e| e.message.contains("handover in progress"));
    let cleared_click = shell.click(&clearable_btn);
    let (cleared_gone, _) = shell.wait(SETTLE, |d| !painted(d, &clearable_row));
    let (still_allowed, read_ok, listed_ok) = io.handle().block_on(async {
        let fetched = c
            .get_lead_thread(clearable.clone())
            .await
            .expect("get_lead_thread");
        let read_reply = parsed(
            &a.call("read_lead_thread", json!({ "thread_id": clearable }))
                .await,
        );
        let peers = parsed(&a.call("list_leads", json!({})).await);
        let in_peers = peers.as_array().is_some_and(|list| {
            list.iter().any(|peer| {
                peer["threads"]
                    .as_array()
                    .is_some_and(|ts| ts.iter().any(|t| t["id"] == json!(clearable)))
            })
        });
        (
            fetched.brief.allowed,
            read_reply["brief"]["id"] == json!(clearable),
            in_peers,
        )
    });
    let from_other = parsed(&io.handle().block_on(b.call(
        "message_lead",
        json!({ "thread_id": clearable, "summary": "Batch size is 500." }),
    )));
    let from_other_cleared = matches!(from_other["state"].as_str(), Some("sending" | "delivered"));
    let (back_from_other, _) = shell.wait(SETTLE, |d| {
        painted(d, &clearable_row) && painted(d, &clearable_btn)
    });
    let seq_before_mine = io
        .handle()
        .block_on(c.get_lead_thread(clearable.clone()))
        .expect("get clearable before reply")
        .brief
        .last_seq;
    let from_mine = parsed(&io.handle().block_on(a.call(
        "message_lead",
        json!({ "thread_id": clearable, "summary": "Thanks, using 500." }),
    )));
    let from_mine_id = text(&from_mine, "/id");
    let from_mine_sent = io
        .handle()
        .block_on(arrives(&c, &maker, &from_mine_id, SETTLE));
    let stale_clear_kept = io.handle().block_on(async {
        c.clear_lead_thread(clearable.clone(), seq_before_mine)
            .await
            .expect("clear up to stale seq");
        c.list_lead_threads(shop.clone())
            .await
            .expect("list_lead_threads")
            .iter()
            .any(|t| t.id == clearable)
    });
    let (back_from_mine, _) = shell.wait(SETTLE, |d| {
        painted(d, &clearable_row) && painted(d, &clearable_btn)
    });
    goal_stub::control_for(&sandbox, &maker, "ask-question", "");
    io.handle().block_on(async {
        message_lead(&mut j, &c, &orders).await;
        let deadline = tokio::time::Instant::now() + SETTLE;
        while tokio::time::Instant::now() < deadline {
            if c.list_active_sessions().await.is_ok_and(|list| {
                list.iter().any(|v| {
                    v.session.id == maker
                        && v.session.state == hyprlayer_core::models::SessionState::AwaitingQuestion
                })
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = a
            .call(
                "message_lead",
                json!({ "thread_id": clearable, "summary": "Hold this one until checked." }),
            )
            .await;
    });
    let seq_before_hold = io
        .handle()
        .block_on(c.get_lead_thread(clearable.clone()))
        .expect("get clearable before hold")
        .brief
        .last_seq;
    let _ = shell.wait(SETTLE, |d| {
        painted(d, &clearable_row) && painted(d, &clearable_btn)
    });
    let cleared_again = shell.click(&clearable_btn);
    let (gone_again, _) = shell.wait(SETTLE, |d| !painted(d, &clearable_row));
    io.handle().block_on(async {
        c.allow_lead_thread(clearable.clone(), false)
            .await
            .expect("disallow clearable");
        c.kill_session(maker.clone()).await.expect("kill maker");
    });
    let (held_back_shown, d_held) = shell.wait(SETTLE, |d| {
        painted(d, &clearable_row) && !painted(d, &clearable_btn)
    });
    let held_back_same_seq = io
        .handle()
        .block_on(c.get_lead_thread(clearable.clone()))
        .expect("get held clearable")
        .brief
        .last_seq
        == seq_before_hold;
    let held_back_waiting = lines(&d_held)
        .iter()
        .any(|line| line == "Check batch export limits: waiting for you");
    j.guard(
        "accepted or earlier blocked handovers can't be cleared, stale clears keep newer replies, clearing hides a settled thread while keeping allowed/read_lead_thread/list_leads, and a new reply or pulled-back waiting message brings it back",
        both_shown
            && in_flight_no_x
            && in_flight_refused
            && earlier_blocked_latest_declined
            && blocked_ui_refreshed
            && earlier_blocked_no_x
            && earlier_blocked_refused
            && cleared_click
            && cleared_gone
            && still_allowed
            && read_ok
            && listed_ok
            && from_other_cleared
            && back_from_other
            && from_mine_sent
            && stale_clear_kept
            && back_from_mine
            && cleared_again
            && gone_again
            && held_back_shown
            && held_back_same_seq
            && held_back_waiting,
        json!({
            "inFlightNoX": in_flight_no_x,
            "inFlightRefused": in_flight_refused,
            "earlierBlockedNoX": earlier_blocked_no_x,
            "earlierBlockedRefused": earlier_blocked_refused,
            "clearedGone": cleared_gone,
            "stillAllowed": still_allowed,
            "readOk": read_ok,
            "listedOk": listed_ok,
            "fromOtherCleared": from_other_cleared,
            "backFromOther": back_from_other,
            "staleClearKept": stale_clear_kept,
            "backFromMine": back_from_mine,
            "heldBackShown": held_back_shown,
            "heldBackSameSeq": held_back_same_seq,
            "heldBackWaiting": held_back_waiting,
        }),
    );

    j.step("coming back to a project draws its Lead panel whole in the first frame");
    let panel = |shell: &mut Shell| {
        let d = shell.dump();
        let top =
            |id: &str, shell: &mut Shell| shell.bounds_of(id).map(|b| f32::from(b.top()).round());
        json!({
            "threads": lines(&d),
            "stats": top("lead-panel-host", shell),
            "running": top("lead-panel-running", shell),
        })
    };
    shell.wait(QUIET, |_| false);
    let settled = panel(&mut shell);
    let late: Vec<Value> = (0..10)
        .filter_map(|_| {
            shell.click(&row);
            let left = shell
                .wait(SETTLE, |d| d["shell"]["route"]["project"] == json!(orders))
                .0;
            shell.wait(QUIET, |_| false);
            shell.link().stalled.store(true, Relaxed);
            shell.click(&format!("projects:{shop}"));
            let first = panel(&mut shell);
            shell.link().stalled.store(false, Relaxed);
            (!left || first != settled).then(|| json!({ "left": left, "first": first }))
        })
        .collect();
    j.guard(
        "ten times out of ten, With other projects is there at once and nothing under it moves",
        late.is_empty()
            && !settled["threads"].as_array().is_none_or(Vec::is_empty)
            && settled["stats"].is_number(),
        json!({ "late": late }),
    );

    j.step("once the other project is removed, the thread still reads, with nothing left to allow");
    drop((a, b));
    io.handle()
        .block_on(c.remove_project(orders.clone(), false))
        .expect("remove_project");
    let removed = |d: &Value| {
        lines(d)
            .iter()
            .any(|line| line.starts_with("Merge the order totals: removed"))
    };
    let (kept, d) = shell.wait(SETTLE, |d| painted(d, &thread_row) && removed(d));
    shell.click(&thread_row);
    let (reads, open) = shell.wait(SETTLE, |d| messages(d).len() > 7);
    j.guard(
        "its row and its messages stay, and the switch is gone",
        kept && reads && !painted(&open, "lead-thread:allow"),
        json!({ "row": removed(&d), "reads": reads, "switch": painted(&open, "lead-thread:allow") }),
    );

    shell.quit();
    io.handle().block_on(server.shutdown(&c));
    j.finish();
}
