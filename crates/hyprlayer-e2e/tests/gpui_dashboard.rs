//! The GPUI Home page against the real server: Get set up while thoughts are unset, the greeting, the
//! status line, the stat pills from linked docs, the knowledge graph's layout, hover, drag, pan,
//! zoom and doc click, Latest activity with a merged PR's archive, its View all and row clicks, an
//! agent waiting on a permission going live and ending in review, and an idle Home drawing no
//! frames but its slow clock's and the hub's pulse, which rests after ten seconds without input or
//! in an inactive window. Needs `--features gpui`.

use std::time::{Duration, UNIX_EPOCH};

use hyprlayer_core::index::indexer::ThoughtQuery;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::claude_stubs;
use hyprlayer_e2e::desktop::{Shell, page, painted, sidebar_line};
use hyprlayer_e2e::fake_gh::{self, FakePr, set_pr};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::plans::shared_thoughts;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_secs(2);

const DOCS: [(&str, &str); 3] = [
    (
        "plans/dashboard-plan.md",
        "---\ntitle: Dashboard plan\ntype: plan\nrelated:\n  - Dashboard research\n---\n\n# Plan\n",
    ),
    (
        "research/dashboard-research.md",
        "---\ntitle: Dashboard research\ntype: research\ntags: [graph]\n---\n\n# Research\n",
    ),
    (
        "notes/dashboard-note.md",
        "---\ntitle: Dashboard note\ntype: note\ntags: [graph]\n---\n\n# Note\n",
    ),
];

/// Two more docs relating to the note, which then outranks the research doc as the hub.
const HUB_DOCS: [(&str, &str); 2] = [
    (
        "notes/dashboard-log.md",
        "---\ntitle: Dashboard log\ntype: note\nrelated:\n  - Dashboard note\n---\n\n# Log\n",
    ),
    (
        "notes/dashboard-spec.md",
        "---\ntitle: Dashboard spec\ntype: note\nrelated:\n  - Dashboard note\n---\n\n# Spec\n",
    ),
];

/// The tables `list_all_workstreams` and `query_docs` read, renamed away so both reads fail.
fn hide_tables(db: &rusqlite::Connection, hidden: bool) {
    for table in ["workstreams", "doc_agents"] {
        let (from, to) = if hidden {
            (table.to_string(), format!("{table}_e2e_hidden"))
        } else {
            (format!("{table}_e2e_hidden"), table.to_string())
        };
        db.execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .expect("rename the table");
    }
}

fn home(dump: &Value) -> &Value {
    &dump["shell"]["dashboard"]["home"]
}

fn renders(dump: &Value) -> u64 {
    dump["renders"].as_u64().unwrap_or(0)
}

fn ticks(dump: &Value) -> u64 {
    dump["shell"]["dashboard"]["ticks"].as_u64().unwrap_or(0)
}

fn graph(dump: &Value) -> &Value {
    &dump["shell"]["dashboard"]["graph"]
}

fn pulses(dump: &Value) -> u64 {
    graph(dump)["pulses"].as_u64().unwrap_or(0)
}

fn node(id: &str) -> String {
    format!("graph:node:{id}")
}

/// Waits until the page stops drawing (a read a click set off can still land), up to 20 s.
fn settle(shell: &mut Shell) {
    let mut last = renders(&shell.dump());
    for _ in 0..10 {
        let (_, d) = shell.wait(QUIET, |_| false);
        if renders(&d) == last {
            return;
        }
        last = renders(&d);
    }
}

/// Frames drawn, slow-clock ticks and hub pulses over `within`, which advances GPUI's clock too.
fn frames(shell: &mut Shell, within: Duration) -> (u64, u64, u64) {
    let before = shell.dump();
    let (_, after) = shell.wait(within, |_| false);
    (
        renders(&after) - renders(&before),
        ticks(&after) - ticks(&before),
        pulses(&after) - pulses(&before),
    )
}

fn session_tab(dump: &Value, session: &str) -> bool {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .any(|t| t["kind"] == "session" && t["key"] == session)
}

fn recent_ids(dump: &Value) -> Vec<String> {
    home(dump)["panels"]["recent"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect()
}

/// The CLI config with its thoughts repo blanked, which the bootstrap reads as not configured.
fn without_thoughts_repo(config: &str) -> String {
    fn blank(v: &mut Value) {
        match v {
            Value::Object(map) => map.iter_mut().for_each(|(k, v)| match k.as_str() {
                "thoughtsRepo" => *v = json!(""),
                _ => blank(v),
            }),
            Value::Array(items) => items.iter_mut().for_each(blank),
            _ => {}
        }
    }
    let mut v: Value = serde_json::from_str(config).expect("the CLI config is JSON");
    blank(&mut v);
    v.to_string()
}

fn band(hour: u64) -> &'static str {
    match hour {
        0..=11 => "morning",
        12..=17 => "afternoon",
        _ => "evening",
    }
}

#[test]
fn gpui_dashboard() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.link_agent_bundle();
    let mut j = Journey::new("gpui_dashboard", &sandbox);
    let gh_state = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    sandbox.stage_tool("claude", claude_stubs::PARALLEL_ASKS);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.git(&repo, &["remote", "add", "github", fake_gh::GITHUB_REMOTE]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();

    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    j.alias(&project, "$PROJECT");

    // With no project Home is FirstRunBlank (gpui_discover), so this unsets thoughts after the import.
    j.step("with a project but thoughts unset, Home centres the search and offers Get set up");
    let config = sandbox.cli_config();
    let saved = std::fs::read_to_string(&config).expect("read the CLI config");
    std::fs::write(&config, without_thoughts_repo(&saved)).expect("unset the thoughts repo");
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1280.0, 800.0);
    let (setup, d) = shell.wait(SETTLE, |d| {
        home(d)["setup"] == json!(true)
            && home(d)["setupSteps"]
                .as_array()
                .is_some_and(|s| s.iter().any(|v| v == "Thoughts"))
            && painted(d, "dashboard:setup")
            && home(d)["status"]["text"] != json!("Loading workstreams…")
    });
    let h = home(&d).clone();
    j.guard(
        "no pills, pins or panels, and the search alone mid-page",
        setup
            && h["pills"].is_null()
            && h["panels"].is_null()
            && h["pins"] == json!([])
            && h["setupSteps"]
                .as_array()
                .is_some_and(|s| s.iter().any(|v| v == "Thoughts"))
            && painted(&d, "dashboard:hero-search"),
        json!({ "setup": h["setup"], "setupSteps": h["setupSteps"], "status": h["status"] }),
    );
    let g = graph(&d).clone();
    j.guard(
        "the graph behind it lies empty",
        g["nodes"] == json!(0) && g["hub"].is_null() && g["pulse"].is_null(),
        json!({ "nodes": g["nodes"], "hub": g["hub"] }),
    );
    shell.click("dashboard:setup");
    let (wizard, d) = shell.wait(SETTLE, |d| {
        d["setup"]["done"].is_object() && d["setup"]["step"] == json!(3)
    });
    j.guard(
        "Get set up opens setup at its first step",
        wizard && painted(&d, "setup-exit"),
        json!({ "step": d["setup"]["step"] }),
    );
    shell.click("setup-exit");
    shell.wait(SETTLE, |d| {
        d["setup"].is_null() && painted(d, "dashboard:setup")
    });
    std::fs::write(&config, &saved).expect("restore the thoughts repo");
    let (back, _) = shell.wait(SETTLE, |d| home(d)["setup"] == json!(false));
    j.guard(
        "restoring the thoughts repo ends setup",
        back,
        json!({ "setup": !back }),
    );

    j.step("seed two workstreams, a third archived with its merged PR, and three linked docs");
    let mut ids = Vec::new();
    for (title, alias) in [
        ("Alpha", "$WS_A"),
        ("Beta", "$WS_B"),
        ("Shipped work", "$WS_SHIPPED"),
    ] {
        let view = io
            .handle()
            .block_on(create_workstream(&mut j, &client, &project, title));
        let id = text(&view, "/item/id");
        j.alias(&id, alias);
        ids.push(id);
    }
    let [alpha, beta, shipped] = <[String; 3]>::try_from(ids).expect("three");
    set_pr(&gh_state, "7", &FakePr::new(7, "MERGED"));
    let archived = io.handle().block_on(async {
        j.call(
            &client,
            Request::AttachWorkstreamPr {
                id: shipped.clone(),
                pr_number: 7,
            },
        )
        .await
        .expect("attach_workstream_pr");
        j.call(
            &client,
            Request::ArchiveWorkstream {
                id: shipped.clone(),
                skip_scripts: false,
            },
        )
        .await
        .expect("archive_workstream");
        client
            .list_archived_workstreams()
            .await
            .ok()
            .and_then(|l| l.into_iter().find(|a| a.item.id == shipped))
    });
    let pr = archived
        .as_ref()
        .map(|a| (a.item.pr_number, serde_json::to_value(&a.info.pr).ok()));
    j.guard(
        "the archive keeps its attached PR, merged",
        pr == Some((Some(7), Some(json!({ "state": "merged", "number": 7 })))),
        json!({ "pr": pr }),
    );
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    // Pinned mtimes fix the docs' order, and with it the graph's layout and which node is uncovered.
    for (i, (rel, body)) in (0u64..).zip(DOCS) {
        let path = shared.join(rel);
        std::fs::create_dir_all(path.parent().expect("a doc dir")).expect("create the doc dir");
        std::fs::write(&path, body).expect("write a doc");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i * 60)))
            .expect("pin the doc's mtime");
    }
    let total = io.handle().block_on(async {
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            let read = client.query_docs(ThoughtQuery::default()).await.ok();
            let titles: Vec<String> = read
                .iter()
                .flat_map(|r| r.items.iter().filter_map(|d| d.fm.title.clone()))
                .collect();
            let indexed = ["Dashboard plan", "Dashboard research", "Dashboard note"]
                .iter()
                .all(|t| titles.iter().any(|have| have == t));
            if indexed || tokio::time::Instant::now() >= deadline {
                return read.filter(|_| indexed).map(|r| r.total);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    j.guard(
        "the server indexes the docs",
        total.is_some(),
        json!({ "total": total }),
    );
    let total = total.unwrap_or(0);

    j.step("Home greets the user and counts what was seeded");
    let (settled, d) = shell.wait(SETTLE, |d| {
        let h = home(d);
        h["pills"]["documents"] == json!(total)
            && h["pills"]["links"] == json!(2)
            && recent_ids(d).len() == 3
            && h["panels"]["shipped"]["pr"] == json!(7)
    });
    let h = home(&d).clone();
    let hour = h["hour"].as_u64().unwrap_or(99);
    j.guard(
        "the page settles on the seeded data, wide enough for its pins",
        settled && page(&d) == "home" && d["shell"]["dashboard"]["wide"] == json!(true),
        json!({ "page": page(&d), "wide": d["shell"]["dashboard"]["wide"] }),
    );
    j.guard(
        "the greeting names the capitalized user for the hour, under the date",
        h["greeting"] == json!(format!("Good {}, E2e", band(hour)))
            && h["date"].as_str().is_some_and(|d| d.contains(" · ")),
        json!({ "name": h["greeting"].as_str().and_then(|g| g.rsplit(", ").next()) }),
    );
    j.guard(
        "with no agent live the status reads all quiet",
        h["status"]
            == json!({ "tone": "ok", "pulse": false, "text": "All quiet. No agents running" }),
        json!({ "status": h["status"] }),
    );
    let hint = format!("The graph shows the 3 linked of the {total} most-recent documents");
    j.guard(
        "the pills count the docs, their ref and topic links, the project and this week's three workstreams",
        h["pills"]
            == json!({
                "documents": total,
                "links": 2,
                "projects": 1,
                "agentsLive": 0,
                "week": 3,
                "hint": hint,
            })
            && h["documents"] == json!(total)
            && painted(&d, "dashboard:pills")
            && painted(&d, "dashboard:hero-search"),
        json!({ "pills": { "links": h["pills"]["links"], "projects": h["pills"]["projects"], "week": h["pills"]["week"] } }),
    );
    let rows: Vec<Value> = h["panels"]["recent"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| json!({ "title": r["title"], "project": r["project"], "archived": r["archived"], "tone": r["tone"] }))
        .collect();
    j.guard(
        "Latest activity lists the merged archive, then the workstreams newest first",
        recent_ids(&d) == [shipped.clone(), beta.clone(), alpha.clone()]
            && recent_ids(&d)
                .iter()
                .all(|id| painted(&d, &format!("dashboard:recent:{id}"))),
        json!({ "rows": rows }),
    );
    let shipped_line = &h["panels"]["shipped"];
    j.guard(
        "Live now is empty and names the last ship and where to start",
        h["panels"]["live"] == json!([])
            && h["panels"]["emptyHint"] == json!("Nothing running.")
            && shipped_line["title"] == json!("Shipped work")
            && h["panels"]["start"] == json!(project)
            && painted(&d, "dashboard:start-agent"),
        json!({ "shipped": { "title": shipped_line["title"], "pr": shipped_line["pr"] }, "start": h["panels"]["start"] }),
    );
    let pins: Vec<Value> = h["pins"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| json!({ "label": p["label"], "pulse": p["pulse"], "border": p["border"] }))
        .collect();
    j.guard(
        "the quiet workstreams pin to the graph, newest first",
        h["pins"]
            .as_array()
            .map(|p| p.iter().map(|p| p["id"].clone()).collect::<Vec<_>>())
            == Some(vec![json!(beta), json!(alpha)])
            && [&beta, &alpha]
                .iter()
                .all(|id| painted(&d, &format!("dashboard:pin:{id}"))),
        json!({ "pins": pins }),
    );

    j.step("the knowledge graph lays out the three linked docs behind Home");
    let doc_ids: Vec<(String, String)> = io.handle().block_on(async {
        let read = client.query_docs(ThoughtQuery::default()).await.ok();
        read.into_iter()
            .flat_map(|r| r.items)
            .filter_map(|d| Some((d.fm.title?, d.id)))
            .collect()
    });
    let id_of = |title: &str| {
        doc_ids
            .iter()
            .find(|(t, _)| t == title)
            .map(|(_, id)| id.clone())
            .unwrap_or_default()
    };
    let (plan_doc, research_doc, note_doc) = (
        id_of("Dashboard plan"),
        id_of("Dashboard research"),
        id_of("Dashboard note"),
    );
    for (id, alias) in [
        (&plan_doc, "$PLAN_DOC"),
        (&research_doc, "$RESEARCH_DOC"),
        (&note_doc, "$NOTE_DOC"),
    ] {
        j.alias(id, alias);
    }
    let docs = [plan_doc.clone(), research_doc.clone(), note_doc.clone()];
    // A test window opens unfocused; the user's comes up in front.
    shell.set_active(true);
    let (laid, d) = shell.wait(SETTLE, |d| {
        graph(d)["laidOut"] == json!(true) && docs.iter().all(|id| painted(d, &node(id)))
    });
    let g = graph(&d).clone();
    j.guard(
        "its three nodes and two links paint, the twice-linked research doc as the hub, and none glows",
        laid && g["nodes"] == json!(3)
            && g["edges"] == json!(2)
            && g["hub"] == json!(research_doc)
            && g["glow"] == json!(0),
        json!({ "nodes": g["nodes"], "edges": g["edges"], "hub": g["hub"], "glow": g["glow"] }),
    );
    // Each edge is masked by the vignette per pixel: a link between two faded corner nodes
    // still shows across the middle.
    let peak = g["edgePeak"].as_f64().unwrap_or(0.0);
    j.guard(
        "a link paints with visible alpha though its ends sit in the vignette",
        peak > 0.1,
        json!({ "visible": peak > 0.1 }),
    );
    j.guard(
        "the hub pulses while the window is active",
        g["pulse"] == json!("running"),
        json!({ "pulse": g["pulse"] }),
    );

    j.step("a node under the pointer is hovered, and the empty backdrop clears it");
    let free = docs.iter().find(|id| {
        shell.hover(&node(id));
        graph(&shell.dump())["hovered"] == json!(id)
    });
    let free = free.cloned().unwrap_or_default();
    let page_box = shell.bounds_of("dashboard").expect("the page is painted");
    // Outside the stage's nodes, whichever way the page's shape leaves its margin, and clear of the
    // sidebar handle's 4px over the page.
    let corner = page_box.origin + gpui::point(gpui::px(8.0), gpui::px(2.0));
    shell.move_to(corner);
    let cleared = graph(&shell.dump())["hovered"].is_null();
    j.guard(
        "an uncovered node hovers, and the backdrop clears it",
        !free.is_empty() && cleared,
        json!({ "hovered": free, "cleared": cleared }),
    );

    j.step("dragging moves a node without opening it, the backdrop pans, the wheel zooms and a double-click resets");
    let at = shell
        .bounds_of(&node(&free))
        .expect("the node is painted")
        .center();
    shell.drag(at, at + gpui::point(gpui::px(30.0), gpui::px(20.0)));
    let d = shell.dump();
    j.guard(
        "the node moves and Home stays",
        graph(&d)["dragged"] == json!(1) && graph(&d)["opened"].is_null() && page(&d) == "home",
        json!({ "dragged": graph(&d)["dragged"], "page": page(&d) }),
    );
    shell.drag(corner, corner + gpui::point(gpui::px(40.0), gpui::px(0.0)));
    let view = graph(&shell.dump())["view"].clone();
    let panned = view["tx"].as_f64().is_some_and(|tx| tx > 0.0) && view["ty"] == json!(0.0);
    shell.scroll(corner, 3.0);
    let view = graph(&shell.dump())["view"].clone();
    let zoomed = view["scale"].as_f64().is_some_and(|s| s > 1.0);
    shell.double_click(corner);
    let d = shell.dump();
    let reset = graph(&d)["view"] == json!({ "scale": 1.0, "tx": 0.0, "ty": 0.0 });
    j.guard(
        "the pan moves the view across, the wheel zooms in, and a double-click puts the view back but not the node",
        panned && zoomed && reset && graph(&d)["dragged"] == json!(1),
        json!({ "panned": panned, "zoomed": zoomed, "reset": reset, "dragged": graph(&d)["dragged"] }),
    );

    j.step("a node's click opens its doc in the Library, and Home comes back as a fresh mount");
    // The drag may have carried the first node under the search, so pick an uncovered one again.
    let free = docs
        .iter()
        .find(|id| {
            shell.hover(&node(id));
            graph(&shell.dump())["hovered"] == json!(id)
        })
        .cloned()
        .unwrap_or_default();
    shell.click(&node(&free));
    let (library, d) = shell.wait(SETTLE, |d| {
        page(d) == "library" && d["shell"]["library"]["selected"] == json!(free)
    });
    let selected = d["shell"]["library"]["selected"].clone();
    shell.chord("nav.back");
    let (back, d) = shell.wait(SETTLE, |d| page(d) == "home" && painted(d, &node(&free)));
    let g = graph(&d).clone();
    j.guard(
        "the Library shows that doc, and back Home the graph has no drags, pan or zoom",
        library
            && back
            && g["opened"] == json!(free)
            && g["dragged"] == json!(0)
            && g["view"] == json!({ "scale": 1.0, "tx": 0.0, "ty": 0.0 }),
        json!({ "library": library, "selected": selected, "opened": g["opened"], "dragged": g["dragged"] }),
    );

    j.step("with the window inactive the idle Home draws no frames but its slow clock's");
    shell.set_active(false);
    settle(&mut shell);
    // The 30 s tick may land inside.
    let (drawn, ticked, pulsed) = frames(&mut shell, IDLE);
    let d = shell.dump();
    j.guard(
        "the hub's pulse pauses, and every frame drawn is a tick's",
        graph(&d)["pulse"] == json!("paused") && pulsed == 0 && drawn == ticked,
        json!({ "pulse": graph(&d)["pulse"], "untickedFrames": drawn.saturating_sub(ticked) }),
    );

    j.step("active again, the hub pulses at no more than 30 frames a second");
    shell.set_active(true);
    let (drawn, ticked, pulsed) = frames(&mut shell, QUIET);
    let cap = QUIET.as_secs() * 30 + 1;
    j.guard(
        "the pulse draws its own frames, capped, and nothing else draws",
        pulsed > 0 && pulsed <= cap && drawn <= ticked + pulsed,
        json!({ "pulses": pulsed > 0, "capped": pulsed <= cap, "unaccounted": drawn.saturating_sub(ticked + pulsed) }),
    );

    j.step("a doc that moves the hub restarts its pulse on the new node");
    let origin = |d: &Value| graph(d)["pulseOrigin"].as_f64();
    let before = origin(&shell.dump());
    for (i, (rel, body)) in (DOCS.len() as u64..).zip(HUB_DOCS) {
        let path = shared.join(rel);
        std::fs::write(&path, body).expect("write a doc");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i * 60)))
            .expect("pin the doc's mtime");
    }
    let (moved, d) = shell.wait(SETTLE, |d| {
        graph(d)["hub"] == json!(note_doc) && graph(d)["pulse"] == json!("running")
    });
    let after = origin(&d);
    j.guard(
        "the note becomes the hub, and its pulse starts later than the old hub's",
        moved && before.is_some() && after > before,
        json!({ "hub": graph(&d)["hub"], "restarted": after > before }),
    );

    j.step("ten seconds without input and the ring finishes its loop and rests; the pointer or a key starts it again");
    settle(&mut shell);
    let (drawn, ticked, pulsed) = frames(&mut shell, IDLE);
    let d = shell.dump();
    j.guard(
        "the pulse rests though the window is active, and every frame drawn is a tick's",
        graph(&d)["pulse"] == json!("paused") && pulsed == 0 && drawn == ticked,
        json!({ "pulse": graph(&d)["pulse"], "untickedFrames": drawn.saturating_sub(ticked) }),
    );
    shell.move_to(corner);
    let (_, _, moved) = frames(&mut shell, QUIET);
    settle(&mut shell);
    shell.key("f12");
    let (_, _, keyed) = frames(&mut shell, QUIET);
    j.guard(
        "the pointer and a key each start it again",
        moved > 0 && keyed > 0,
        json!({ "pointer": moved > 0, "key": keyed > 0 }),
    );
    // The fleet's own frames are measured below with the pulse paused.
    shell.set_active(false);

    j.step("the hero search opens the palette");
    shell.click("dashboard:hero-search");
    let d = shell.dump();
    let opened = d["shell"]["overlay"]["kind"] == json!("search");
    shell.key("escape");
    j.guard(
        "a click opens search and Escape closes it",
        opened && shell.dump()["shell"]["overlay"].is_null(),
        json!({ "opened": opened }),
    );

    j.step("Latest activity's View all opens the archive");
    shell.click("dashboard:view-all");
    let (open, d) = shell.wait(SETTLE, |d| {
        d["shell"]["overlay"]["kind"] == json!("archive")
            && painted(d, &format!("archive:{shipped}"))
    });
    j.guard(
        "the archive panel lists the shipped workstream",
        open,
        json!({ "overlay": d["shell"]["overlay"]["kind"] }),
    );
    shell.nav(|n, window, cx| n.close_overlay(window, cx));

    j.step("a recent row opens its workstream");
    let row = format!("dashboard:recent:{alpha}");
    let clicked = shell.click(&row);
    let (opened, d) = shell.wait(SETTLE, |d| page(d) == "workstream");
    j.guard(
        "the row's workstream page shows",
        clicked && opened && d["shell"]["route"]["workstream"] == json!(alpha),
        json!({ "route": d["shell"]["route"] }),
    );
    shell.chord("nav.back");
    let (back, _) = shell.wait(SETTLE, |d| page(d) == "home" && painted(d, &row));
    j.guard("nav.back returns Home", back, json!({}));

    j.step("an agent waiting on a permission goes live, from the server's registry");
    let session = io.handle().block_on(async {
        let (session, _, stream, events) = client
            .start_stage_session_stream(
                beta.clone(),
                Stage::General,
                "PARALLEL_ASKS".into(),
                Vec::new(),
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..StreamStartOpts::default()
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
        let _ = client.cancel_stream(stream).await;
        drop(events);
        session.id
    });
    j.alias(&session, "$SESSION");
    let card_id = format!("dashboard:live:{beta}");
    let (waiting, d) = shell.wait(SETTLE, |d| {
        home(d)["status"]["text"] == json!("1 agent waiting on you") && painted(d, &card_id)
    });
    let h = home(&d).clone();
    let card = &h["panels"]["live"][0];
    // The registry knows no ask, so the card shows the branch until a tab opens the session.
    let branch_line = card["detail"].clone();
    j.guard(
        "the status, its card and its pin pulse in the attention tone, and the Live now badge counts workstreams",
        waiting
            && h["status"]["tone"] == json!("attention")
            && h["status"]["pulse"] == json!(true)
            && d["shell"]["dashboard"]["liveBadge"] == json!("1 workstream")
            && d["shell"]["dashboard"]["runningPill"].is_null()
            && card["id"] == json!(beta)
            && card["sessionId"] == json!(session)
            && card["pulse"] == json!(true)
            && h["pins"][0]["label"] == json!("Beta · needs you")
            && painted(&d, &format!("dashboard:pin:{beta}")),
        json!({
            "status": h["status"],
            "liveBadge": d["shell"]["dashboard"]["liveBadge"],
            "runningPill": d["shell"]["dashboard"]["runningPill"],
            "card": { "activity": card["activity"], "badge": card["badge"], "tone": card["tone"] },
            "pin": { "label": h["pins"][0]["label"], "border": h["pins"][0]["border"] },
        }),
    );
    let (drawn, ticked, _) = frames(&mut shell, QUIET);
    j.guard(
        "the pulsing dots draw frames of their own",
        drawn > ticked,
        json!({ "drawsUnticked": drawn > ticked }),
    );

    j.step("its card opens the workstream on the agent's tab, whose transcript then speaks for it");
    shell.click(&card_id);
    let (opened, d) = shell.wait(SETTLE, |d| {
        page(d) == "workstream" && session_tab(d, &session)
    });
    j.guard(
        "the workstream shows with the session's tab",
        opened && d["shell"]["route"]["workstream"] == json!(beta),
        json!({ "route": d["shell"]["route"] }),
    );
    shell.chord("nav.back");
    let (line, d) = shell.wait(SETTLE, |d| {
        let card = &home(d)["panels"]["live"][0];
        page(d) == "home" && card["activity"] == "needs-you" && card["detail"] != branch_line
    });
    j.guard(
        "the card names the ask it waits on",
        line,
        json!({ "detail": home(&d)["panels"]["live"][0]["detail"] }),
    );

    let allow = |j: &mut Journey, request_id: &str| {
        io.handle()
            .block_on(j.call(
                &client,
                Request::RespondPermission {
                    session_id: session.clone(),
                    request_id: request_id.into(),
                    allow: true,
                    message: None,
                },
            ))
            .expect("respond_permission");
    };
    j.step("with two permissions pending, its sidebar row moves on when another client answers the one it shows");
    shell.click(&card_id);
    let asks = |d: &Value, key: &str| {
        sidebar_line(d, &beta).is_some_and(|line| line.ends_with(&format!("key: \"{key}\"")))
    };
    let (shown, _) = shell.wait(SETTLE, |d| page(d) == "workstream" && asks(d, "b"));
    allow(&mut j, "req-b");
    let (moved_on, d) = shell.wait(SETTLE, |d| asks(d, "a"));
    j.guard(
        "the row names the permission still pending",
        shown && moved_on,
        json!({ "line": sidebar_line(&d, &beta) }),
    );
    shell.chord("nav.back");

    j.step("answered, its turn ends and the card waits for review");
    allow(&mut j, "req-a");
    let (review, d) = shell.wait(SETTLE, |d| {
        home(d)["status"]["text"] == json!("1 in review")
    });
    let card = &home(&d)["panels"]["live"][0];
    j.guard(
        "the status and card read review, and nothing pulses",
        review
            && home(&d)["status"]["pulse"] == json!(false)
            && card["pulse"] == json!(false)
            && card["detail"] == json!({ "text": "demo · turn finished, ready for review" }),
        json!({ "status": home(&d)["status"], "card": { "activity": card["activity"], "badge": card["badge"], "detail": card["detail"] } }),
    );
    settle(&mut shell);
    let (drawn, ticked, pulsed) = frames(&mut shell, IDLE);
    j.guard(
        "with no pulse left, every frame drawn is a tick's",
        drawn == ticked && pulsed == 0,
        json!({ "untickedFrames": drawn.saturating_sub(ticked) }),
    );

    j.step("a request of several lines keeps its card one line tall");
    let one_line = shell.bounds_of(&card_id).map(|b| b.size.height);
    shell.click(&card_id);
    shell.wait(SETTLE, |d| {
        page(d) == "workstream" && session_tab(d, &session)
    });
    shell.click("composer:input");
    shell.type_text("LONG_ASK");
    shell.key("enter");
    let (asked, _) = shell.wait(SETTLE, |d| {
        sidebar_line(d, &beta).is_some_and(|line| line.contains("second line"))
    });
    shell.chord("nav.back");
    let (named, d) = shell.wait(SETTLE, |d| {
        page(d) == "home"
            && painted(d, &card_id)
            && home(d)["panels"]["live"][0]["detail"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("second line"))
    });
    let detail = home(&d)["panels"]["live"][0]["detail"].clone();
    let wrapped = shell.bounds_of(&card_id).map(|b| b.size.height);
    allow(&mut j, "req-l");
    let (done, _) = shell.wait(SETTLE, |d| {
        home(d)["status"]["text"] == json!("1 in review")
    });
    j.guard(
        "the card is as tall as it was with a one-line detail",
        asked && named && done && one_line.is_some() && wrapped == one_line,
        json!({ "asked": asked, "named": named, "detail": detail, "sameHeight": wrapped == one_line }),
    );

    j.step(
        "with more workstreams and agents than fit, the palette keeps its rows' height and scrolls",
    );
    for n in 1..=6 {
        io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project,
            &format!("Crowd {n}"),
        ));
    }
    shell.chord("search.open");
    let hits = |d: &Value| -> Vec<String> {
        (d["shell"]["overlay"]["hits"]
            .as_array()
            .into_iter()
            .flatten())
        .filter_map(|h| h.as_str().map(str::to_string))
        .collect()
    };
    let (crowded, d) = shell.wait(SETTLE, |d| hits(d).len() > 8 && painted(d, "search"));
    let hits = hits(&d);
    let whole = |shell: &mut Shell, id: Option<&String>| {
        id.and_then(|id| shell.bounds_of(id))
            .is_some_and(|b| b.size.height == gpui::px(36.0))
    };
    let first = whole(&mut shell, hits.first());
    shell.key("up");
    shell.next_frames(1);
    let last = whole(&mut shell, hits.last());
    j.guard(
        "the first row is a full row tall, and so is the last once Up wraps to it",
        crowded && first && last,
        json!({ "crowded": crowded, "first": first, "last": last }),
    );

    j.step(
        "at 1180 wide and the largest text the palette fits the window and the greeting is whole",
    );
    let window = shell.bounds().size;
    shell.resize(1180.0, 800.0);
    for _ in 0..4 {
        shell.chord("view.zoomIn");
    }
    shell.key("down");
    shell.key("up");
    shell.next_frames(1);
    let last = hits.last().and_then(|id| shell.bounds_of(id)).is_some();
    let fits = shell
        .bounds_of("search")
        .is_some_and(|b| b.bottom() < shell.bounds().size.height);
    shell.key("escape");
    let widths = |shell: &mut Shell| {
        ["dashboard:greeting", "dashboard:discover"]
            .map(|id| shell.bounds_of(id).map_or(0.0, |b| f32::from(b.size.width)))
    };
    let largest = widths(&mut shell);
    shell.chord("view.zoomReset");
    let normal = widths(&mut shell);
    shell.resize(f32::from(window.width), f32::from(window.height));
    let whole = normal[0] > 0.0 && largest[0] / normal[0] > 0.98 * largest[1] / normal[1];
    j.guard(
        "the palette ends above the window's edge with its last row in reach, and the greeting grows as much as the button beside it",
        fits && last && whole,
        json!({ "fits": fits, "lastRow": last, "greetingWhole": whole }),
    );

    j.step("on a fresh launch whose workstreams and docs reads fail, Home reads them as empty");
    let db = rusqlite::Connection::open(sandbox.app_data.join("hyprlayer.db"))
        .expect("open the profile db");
    db.busy_timeout(SETTLE).expect("set the busy timeout");
    hide_tables(&db, true);
    let mut shell = shell.reopen(&io, &sandbox);
    shell.resize(1280.0, 800.0);
    let (settled, d) = shell.wait(SETTLE, |d| {
        page(d) == "home"
            && home(d)["status"]["text"] == json!("All quiet. No agents running")
            && home(d)["panels"]["emptyHint"] == json!("Nothing running.")
            && home(d)["noDocs"] == json!(true)
            && painted(d, "dashboard:no-docs")
    });
    hide_tables(&db, false);
    j.guard(
        "the status and live panel read idle, not loading, and No documents yet shows",
        settled,
        json!({
            "status": home(&d)["status"]["text"],
            "emptyHint": home(&d)["panels"]["emptyHint"],
            "noDocs": home(&d)["noDocs"],
        }),
    );

    j.step("with thoughts set up and a project, missing Git keeps Home panels and lists CLIs");
    io.handle().block_on(async {
        j.call(
            &client,
            Request::SetBinaryOverride {
                kind: hyprlayer_core::process::binaries::BinaryKind::Git,
                path: Some(
                    sandbox
                        .root
                        .join("absent")
                        .join("git")
                        .display()
                        .to_string(),
                ),
            },
        )
        .await
        .expect("override git to absent");
    });
    let (listed, d) = shell.wait(SETTLE, |d| {
        home(d)["setup"] == json!(false)
            && home(d)["panels"].is_object()
            && home(d)["setupSteps"] == json!(["CLIs"])
            && painted(d, "dashboard:setup")
    });
    io.handle().block_on(async {
        j.call(
            &client,
            Request::SetBinaryOverride {
                kind: hyprlayer_core::process::binaries::BinaryKind::Git,
                path: None,
            },
        )
        .await
        .expect("clear git override");
    });
    j.guard(
        "Home keeps its panels and shows Finish setup for CLIs while Git is missing",
        listed,
        json!({
            "setup": home(&d)["setup"],
            "hasPanels": home(&d)["panels"].is_object(),
            "setupSteps": home(&d)["setupSteps"],
        }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
