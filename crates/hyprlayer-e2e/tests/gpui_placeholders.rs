//! Each input's placeholder ink against its Tauri class: `placeholder:text-ink-dim` on the Lead's
//! ask bar, the archive filter, a question's own answer and the sessions popover's filters, `/50`
//! on the search and prompt palettes and the script editor, and `ui.tsx`'s `/70` elsewhere. Needs
//! `--features gpui`.

use std::time::{Duration, Instant};

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::set_level;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, text, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::streams::StreamStartOpts;
use hyprlayer_ui::input::placeholder_ink;
use hyprlayer_ui::theme::tokens;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);

const LEAD: &str = "Ask the Lead to start, check or land work…";
const ARCHIVE: &str = "Filter by branch or project";
const SEARCH: &str = "Search workstreams, documents, agents…";
const PROMPTS: &str = "Run a prompt…";
const SETUP: &str = "# install deps & prepare the worktree\nnpm install";
const ANSWER: &str = "Type your answer…";
const SESSIONS: &str = "Filter by title or prompt";
const ARCHIVED: &str = "Filter by name or model";

/// The placeholder's ink as a fraction of `ink-dim`, `None` when it isn't `ink-dim` at all.
fn alpha(shell: &mut Shell, placeholder: &str) -> Option<f64> {
    shell.cx.read(|cx| {
        let dim = tokens(cx).ink_dim;
        placeholder_ink(placeholder, cx)
            .filter(|ink| (ink.h, ink.s, ink.l) == (dim.h, dim.s, dim.l))
            .map(|ink| (f64::from(ink.a) / f64::from(dim.a) * 100.0).round() / 100.0)
    })
}

/// Waits for the input to lay out, then compares its ink.
fn ink(shell: &mut Shell, placeholder: &str, want: f64) -> (bool, Value) {
    let deadline = Instant::now() + PAINT;
    let got = loop {
        let got = alpha(shell, placeholder);
        if got.is_some() || Instant::now() >= deadline {
            break got;
        }
        shell.wait(Duration::from_millis(100), |_| false);
    };
    (got == Some(want), json!({ "alpha": got }))
}

/// Escape, then a frame per poll until the dialog's exit transition ends.
fn close_project_settings(shell: &mut Shell) {
    shell.key("escape");
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        shell.ask(json!({ "op": "state" }));
        let (gone, _) = shell.wait(Duration::from_millis(100), |d| {
            d["shell"]["projectSettings"].is_null()
        });
        if gone {
            return;
        }
    }
}

fn overlay(d: &Value) -> &Value {
    &d["shell"]["overlay"]
}

/// The painted id of the question card's "Other…" row.
fn other_row(d: &Value) -> Option<String> {
    d["painted"].as_array()?.iter().find_map(|p| {
        p.as_str()
            .filter(|id| id.starts_with("question:") && id.ends_with(":other"))
            .map(str::to_string)
    })
}

#[test]
fn gpui_placeholders() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    hyprlayer_e2e::goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_placeholders", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    // The Lead's dock shows on the board only with agent control on.
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let ws = io.handle().block_on(async {
        let view = create_workstream(&mut j, &client, &project, "Placeholders").await;
        let ws = text(&view, "/item/id");
        let (session, _, stream, events) = client
            .start_stage_session_stream(
                ws.clone(),
                Stage::General,
                "Ask a question".into(),
                vec![],
                StreamStartOpts {
                    harness: Some(Harness::Claude),
                    ..StreamStartOpts::default()
                },
            )
            .await
            .expect("start_stage_session");
        hyprlayer_e2e::goal_stub::control_for(&sandbox, &session.id, "ask-question", "1");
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
        ws
    });
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1440.0, 900.0);

    j.step("the Lead's ask bar paints its placeholder in full ink-dim, as LeadDock's does");
    let row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &row));
    shell.click(&row);
    let (docked, _) = shell.wait(SETTLE, |d| painted(d, "lead-dock"));
    let (full, evidence) = ink(&mut shell, LEAD, 1.0);
    j.guard("ink-dim at full", docked && full, evidence);

    j.step("the archive filter's is full ink-dim, as ArchivedWorktreesPopover's is");
    shell.click("quick-settings");
    shell.wait(SETTLE, |d| painted(d, "quick-settings:link:archived"));
    shell.click("quick-settings:link:archived");
    let (open, _) = shell.wait(SETTLE, |d| overlay(d)["kind"] == json!("archive"));
    let (full, evidence) = ink(&mut shell, ARCHIVE, 1.0);
    j.guard("ink-dim at full", open && full, evidence);
    shell.key("escape");
    shell.wait(PAINT, |d| overlay(d).is_null());

    j.step("the search palette's is ink-dim/50, as SearchPalette's is");
    shell.chord("search.open");
    shell.wait(SETTLE, |d| !overlay(d).is_null());
    let (half, evidence) = ink(&mut shell, SEARCH, 0.5);
    j.guard("ink-dim at half", half, evidence);
    shell.key("escape");
    shell.wait(PAINT, |d| overlay(d).is_null());

    j.step("the prompt palette's is ink-dim/50, as PromptPalette's is");
    shell.chord("prompts.palette");
    shell.wait(SETTLE, |d| !overlay(d).is_null());
    let (half, evidence) = ink(&mut shell, PROMPTS, 0.5);
    j.guard("ink-dim at half", half, evidence);
    shell.key("escape");
    shell.wait(PAINT, |d| overlay(d).is_null());

    j.step("the script editor's is ink-dim/50, as ScriptEditor's is");
    let path = project.clone();
    shell.nav(move |n, window, cx| n.project_settings(&path, window, cx));
    let (ready, _) = shell.wait(SETTLE, |d| {
        d["shell"]["projectSettings"]["scripts"]["state"] == json!("ready")
    });
    let (half, evidence) = ink(&mut shell, SETUP, 0.5);
    j.guard("ink-dim at half", ready && half, evidence);
    close_project_settings(&mut shell);

    j.step("a question's own answer is full ink-dim, as QuestionPrompt's is");
    let card = format!("card:{ws}");
    shell.wait(SETTLE, |d| painted(d, &card));
    shell.click(&card);
    let (asked, d) = shell.wait(SETTLE, |d| other_row(d).is_some());
    let toggled = other_row(&d).is_some_and(|id| shell.click(&id));
    let (full, evidence) = ink(&mut shell, ANSWER, 1.0);
    j.guard("ink-dim at full", asked && toggled && full, evidence);

    j.step("the sessions popover's filters are full ink-dim, as AgentSessionsPopover's and ArchivedSessionsList's are");
    shell.click("status-sessions");
    let (open, _) = shell.wait(SETTLE, |d| painted(d, "sessions-popover"));
    let (current, current_ink) = ink(&mut shell, SESSIONS, 1.0);
    shell.click("sessions-view:archived");
    let (archived, archived_ink) = ink(&mut shell, ARCHIVED, 1.0);
    j.guard(
        "ink-dim at full in both views",
        open && current && archived,
        json!({ "current": current_ink, "archived": archived_ink }),
    );
    shell.key("escape");

    shell.quit();
    drop(server);
    j.finish();
}
