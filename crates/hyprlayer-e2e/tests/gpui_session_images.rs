#![cfg(unix)] // windows: not yet ported

use std::time::Duration;

use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::rpc::SessionImage;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const SHOT: &[u8] = include_bytes!("../../../docs/assets/hero.png");
const SHOT_SIZE: (f64, f64) = (2832., 1704.);

fn image<'a>(dump: &'a Value, path: &str) -> &'a Value {
    dump["session"]["images"]
        .as_array()
        .and_then(|all| all.iter().find(|i| i["path"] == path))
        .unwrap_or(&Value::Null)
}

fn reply_row(dump: &Value) -> Option<String> {
    dump["session"]["rows"]
        .as_array()?
        .iter()
        .find(|r| {
            r["kind"] == "assistant"
                && r["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("Here is the screenshot"))
        })
        .and_then(|r| r["id"].as_str().map(str::to_string))
}

#[test]
fn gpui_session_images() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_session_images", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Shots"));
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS");

    let shots = sandbox.root.join("shots");
    std::fs::create_dir_all(&shots).expect("create the shots dir");
    let shot = shots.join("tooltips.png").display().to_string();
    let gone = shots.join("gone.png").display().to_string();
    let unnamed = shots.join("unnamed.png").display().to_string();
    std::fs::write(&shot, SHOT).expect("write the screenshot");
    std::fs::write(&unnamed, SHOT).expect("write the unnamed image");
    j.alias(shots.display().to_string(), "$SHOTS");
    let reply =
        format!("Here is the screenshot: ![tooltips]({shot})\\n\\nThe earlier capture was {gone}.");
    goal_stub::control(
        &sandbox,
        "script",
        &format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"{reply}"}}]}},"session_id":"{{sid}}"}}"#
        ),
    );
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "take a screenshot of the tooltips".into(),
            Vec::new(),
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..StreamStartOpts::default()
            },
        ))
        .expect("start_stage_session");
    j.alias(&session.id, "$SESSION");
    io.handle()
        .block_on(j.call(
            &client,
            Request::LaunchAndConverse {
                session_id: session.id.clone(),
            },
        ))
        .expect("launch_and_converse");
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400., 860.);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.open_session(&ws, &session.id, SETTLE);

    j.step("a reply that names a screenshot shows it inline, fitted inside 560 by 320 at its own aspect ratio");
    let (shown, d) = shell.wait(SETTLE, |d| {
        image(d, &shot)["state"] == "shown" && image(d, &gone)["state"] == "failed"
    });
    goal_stub::clear(&sandbox, "script");
    let row = reply_row(&d).unwrap_or_default();
    let card = format!("image:{row}:{shot}");
    let preview = format!("{card}#preview");
    let (painted_preview, _) = shell.wait(SETTLE, |d| painted(d, &preview));
    let frame = shell.bounds_of(&preview).map(|b| {
        (
            f64::from(f32::from(b.size.width)),
            f64::from(f32::from(b.size.height)),
        )
    });
    let fitted = frame.is_some_and(|(w, h)| {
        let ratio = SHOT_SIZE.0 / SHOT_SIZE.1;
        w <= 561. && h <= 321. && (w / h - ratio).abs() < 0.02
    });
    j.guard(
        "the screenshot is read through the server at full size and its preview keeps the ratio inside the bounds",
        shown
            && painted_preview
            && fitted
            && image(&d, &shot)["width"] == SHOT_SIZE.0 as u64
            && image(&d, &shot)["height"] == SHOT_SIZE.1 as u64,
        json!({ "shown": shown, "painted": painted_preview, "fitted": fitted }),
    );

    j.step("a path to a file that is gone shows a quiet placeholder with the path");
    let placeholder = format!("image:{row}:{gone}");
    let missing = image(&d, &gone)["reason"] == "missing";
    let (chip, _) = shell.wait(SETTLE, |d| painted(d, &placeholder));
    j.guard(
        "the missing file reads as missing and its placeholder chip is painted",
        missing && chip,
        json!({ "missing": missing, "chip": chip }),
    );

    j.step("the toggle minimizes the preview to its one-line chip and expands it back");
    let toggle = format!("{card}#toggle");
    let minimized = shell.click(&toggle)
        && shell
            .wait(SETTLE, |d| {
                image(d, &shot)["minimized"] == true && !painted(d, &preview) && painted(d, &card)
            })
            .0;
    let expanded = shell.click(&toggle)
        && shell
            .wait(SETTLE, |d| {
                image(d, &shot)["minimized"] == false && painted(d, &preview)
            })
            .0;
    j.guard(
        "minimize hides the preview but keeps the chip, and expand brings the preview back",
        minimized && expanded,
        json!({ "minimized": minimized, "expanded": expanded }),
    );

    j.step("clicking the preview opens it larger, and Escape closes it");
    let opened = shell.click(&preview) && shell.wait(SETTLE, |d| painted(d, "image-lightbox")).0;
    shell.key("escape");
    let closed = shell.wait(SETTLE, |d| !painted(d, "image-lightbox")).0;
    j.guard(
        "the lightbox opens on a click and Escape closes it",
        opened && closed,
        json!({ "opened": opened, "closed": closed }),
    );

    j.step("the server refuses an image the session never named");
    let answer = io
        .handle()
        .block_on(client.read_session_image(session.id.clone(), unnamed.clone()));
    let refused = matches!(answer, Ok(SessionImage::Unreferenced));
    j.guard(
        "read_session_image answers unreferenced for a path absent from the session's log",
        refused,
        json!({ "refused": refused }),
    );

    shell.quit();
    j.finish();
}
