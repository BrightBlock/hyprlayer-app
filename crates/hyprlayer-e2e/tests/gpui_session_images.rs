use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hyprlayer_client::hosts::{Host, Target};
use hyprlayer_client::ssh::Ssh;
use hyprlayer_core::{Harness, Stage};
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, painted, relayed_ssh};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::rpc::SessionImage;
use hyprlayer_server::streams::StreamStartOpts;

const SETTLE: Duration = Duration::from_secs(30);
const SHOT: &[u8] = include_bytes!("../../../docs/assets/hero.png");
const SHOT_SIZE: (f64, f64) = (2832., 1704.);
const ANIMATED_WEBP: &[u8] = include_bytes!("../fixtures/images/animated-panic.webp");
const STILL_WEBP: &[u8] = include_bytes!("../fixtures/images/still-lossy.webp");
const CMYK_JPEG: &[u8] = include_bytes!("../fixtures/images/cmyk-red.jpg");

fn animated_gif(width: u16, height: u16, frames: usize) -> Vec<u8> {
    let head = [
        b"GIF89a".to_vec(),
        width.to_le_bytes().to_vec(),
        height.to_le_bytes().to_vec(),
        vec![0x80, 0x00, 0x00, 0, 0, 0, 255, 255, 255, 0x21, 0xff, 0x0b],
        b"NETSCAPE2.0".to_vec(),
        vec![0x03, 0x01, 0x00, 0x00, 0x00],
    ];
    let frame = [
        0x21, 0xf9, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0x00, 0x02,
        0x02, 0x44, 0x01, 0x00,
    ];
    head.into_iter()
        .flatten()
        .chain(std::iter::repeat_n(frame, frames).flatten())
        .chain([0x3b])
        .collect()
}

fn image<'a>(dump: &'a Value, path: &str) -> &'a Value {
    dump["session"]["images"]
        .as_array()
        .and_then(|all| all.iter().find(|i| i["path"] == path))
        .unwrap_or(&Value::Null)
}

fn opened_paths(dump: &Value, path: &str) -> usize {
    dump["effects"].as_array().map_or(0, |effects| {
        effects
            .iter()
            .filter(|e| e["op"] == "openPath" && e["path"] == path)
            .count()
    })
}

fn row_of(dump: &Value, kind: &str, marker: &str) -> Option<String> {
    dump["session"]["rows"]
        .as_array()?
        .iter()
        .find(|r| r["kind"] == kind && r["text"].as_str().is_some_and(|t| t.contains(marker)))
        .and_then(|r| r["id"].as_str().map(str::to_string))
}

fn reply_row(dump: &Value, marker: &str) -> Option<String> {
    row_of(dump, "assistant", marker)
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
    let before = shots.join("before.png").display().to_string();
    let after = "shots/after (1).png".to_string();
    let in_worktree = std::path::Path::new(&text(&view, "/item/worktreePath")).join(&after);
    std::fs::create_dir_all(in_worktree.parent().expect("a parent dir"))
        .expect("create the worktree shots dir");
    std::fs::write(&before, SHOT).expect("write the before image");
    std::fs::write(&in_worktree, SHOT).expect("write the after image");
    let huge = shots.join("capture.png").display().to_string();
    let mut oversized = SHOT.to_vec();
    oversized.resize(11 * 1024 * 1024, 0);
    std::fs::write(&huge, oversized).expect("write the oversized image");
    let anim = shots.join("spinner.gif").display().to_string();
    std::fs::write(&anim, animated_gif(64, 48, 2)).expect("write the animated gif");
    let webp = shots.join("loader.webp").display().to_string();
    std::fs::write(&webp, ANIMATED_WEBP).expect("write the animated webp");
    let still = shots.join("banner.webp").display().to_string();
    std::fs::write(&still, STILL_WEBP).expect("write the still webp");
    let cmyk = shots.join("print.jpg").display().to_string();
    std::fs::write(&cmyk, CMYK_JPEG).expect("write the cmyk jpeg");
    j.alias(shots.display().to_string(), "$SHOTS");
    let replies = [
        format!("Here is the screenshot: ![tooltips]({shot})"),
        format!("The earlier capture was {gone}."),
        format!("Side by side: ![before]({before}) ![after]({after})"),
        format!("The spinner: ![spinner]({anim}) and once more ![spinner]({anim})"),
        format!("The full capture is {huge}."),
        format!("The loader is {webp}."),
        format!("The banner is {still}."),
        format!("The print proof is {cmyk}."),
    ];
    let script: String = replies
        .iter()
        .enumerate()
        .map(|(n, reply)| {
            json!({
                "type": "assistant",
                "message": {
                    "id": format!("msg_shot_{n}"),
                    "role": "assistant",
                    "content": [{ "type": "text", "text": reply }],
                },
                "session_id": "{sid}",
            })
            .to_string()
                + "\n"
        })
        .collect();
    goal_stub::control(&sandbox, "script", &script);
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
    shell.resize(1400., 1800.);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.open_session(&ws, &session.id, SETTLE);

    j.step("a reply that names a screenshot shows it inline, fitted inside 560 by 320 at its own aspect ratio");
    let (shown, d) = shell.wait(SETTLE, |d| {
        image(d, &shot)["state"] == "shown" && image(d, &gone)["state"] == "failed"
    });
    goal_stub::clear(&sandbox, "script");
    let row = reply_row(&d, "Here is the screenshot").unwrap_or_default();
    let gone_row = reply_row(&d, "The earlier capture").unwrap_or_default();
    let pair_row = reply_row(&d, "Side by side").unwrap_or_default();
    let anim_row = reply_row(&d, "The spinner").unwrap_or_default();
    let huge_row = reply_row(&d, "The full capture").unwrap_or_default();
    let webp_row = reply_row(&d, "The loader").unwrap_or_default();
    let still_row = reply_row(&d, "The banner").unwrap_or_default();
    let cmyk_row = reply_row(&d, "The print proof").unwrap_or_default();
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
    let placeholder = format!("image:{gone_row}:{gone}");
    let missing = image(&d, &gone)["reason"] == "missing";
    let (chip, _) = shell.wait(SETTLE, |d| painted(d, &placeholder));
    j.guard(
        "the missing file reads as missing and its placeholder chip is painted",
        missing && chip,
        json!({ "missing": missing, "chip": chip }),
    );

    j.step("clicking the placeholder once the file exists tries again and shows it");
    std::fs::write(&gone, SHOT).expect("write the missing image");
    let retried = shell.click(&placeholder)
        && shell
            .wait(SETTLE, |d| {
                image(d, &gone)["state"] == "shown"
                    && painted(d, &format!("image:{gone_row}:{gone}#preview"))
            })
            .0;
    j.guard(
        "a click on the failed chip reads the file again and the preview replaces the chip",
        retried,
        json!({ "retried": retried }),
    );

    j.step("an animated GIF named twice in one reply shows one card with its first frame only");
    let anim_card = format!("image:{anim_row}:{anim}");
    let (single, d) = shell.wait(SETTLE, |d| {
        painted(d, &format!("{anim_card}#preview")) && image(d, &anim)["state"] == "shown"
    });
    let no_gallery = !painted(&d, &format!("gallery:{anim_row}"));
    let first_frame = d["session"]["imageCache"]["multiFrame"] == 0;
    let size = image(&d, &anim)["width"] == 64 && image(&d, &anim)["height"] == 48;
    j.guard(
        "the repeated path folds into one card, and the cached GIF holds one still frame at its own size",
        single && no_gallery && first_frame && size,
        json!({ "single": single, "noGallery": no_gallery, "firstFrame": first_frame, "size": size }),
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

    j.step("a reply naming two images, one by a relative path with a space and (1) in its name, shows one gallery card of thumbnails that minimizes as one");
    let gallery = format!("gallery:{pair_row}");
    let thumbs = [
        format!("image:{pair_row}:{before}#thumb"),
        format!("image:{pair_row}:{after}#thumb"),
    ];
    let (strip, _) = shell.wait(SETTLE, |d| {
        painted(d, &gallery)
            && thumbs.iter().all(|t| painted(d, t))
            && image(d, &before)["state"] == "shown"
            && image(d, &after)["state"] == "shown"
    });
    let sizes: Vec<(f64, f64)> = thumbs
        .iter()
        .filter_map(|t| shell.bounds_of(t))
        .map(|b| {
            (
                f64::from(f32::from(b.size.width)),
                f64::from(f32::from(b.size.height)),
            )
        })
        .collect();
    let thumb_h = sizes.len() == 2
        && (sizes[0].1 - sizes[1].1).abs() < 0.5
        && sizes
            .iter()
            .all(|(w, h)| (w / h - SHOT_SIZE.0 / SHOT_SIZE.1).abs() < 0.03);
    let gallery_toggle = format!("{gallery}#toggle");
    let folded = shell.click(&gallery_toggle)
        && shell
            .wait(SETTLE, |d| {
                painted(d, &gallery) && !thumbs.iter().any(|t| painted(d, t))
            })
            .0;
    let unfolded = shell.click(&gallery_toggle)
        && shell
            .wait(SETTLE, |d| thumbs.iter().all(|t| painted(d, t)))
            .0;
    j.guard(
        "both images sit in one card as thumbnails of one height at their own ratio, and its toggle hides and shows them together",
        strip && thumb_h && folded && unfolded,
        json!({ "strip": strip, "thumbs": thumb_h, "folded": folded, "unfolded": unfolded }),
    );

    j.step("a thumbnail opens the lightbox at that image, and prev, next and the arrow keys step through the set");
    let at = |d: &Value, index: u64| {
        d["session"]["imageLightbox"]["index"] == index
            && d["session"]["imageLightbox"]["count"] == 2
    };
    let hovered = !shell.hover_tips(&thumbs[1]).is_empty();
    shell.move_to(gpui::point(gpui::px(600.0), gpui::px(300.0)));
    shell.advance_clock(Duration::from_secs(1));
    shell.hover(&thumbs[1]);
    shell.advance_clock(Duration::from_millis(150));
    let opened_at = shell.click(&thumbs[1])
        && shell
            .wait(SETTLE, |d| painted(d, "image-lightbox") && at(d, 1))
            .0;
    shell.next_frames(3);
    shell.advance_clock(Duration::from_secs(1));
    let over: Vec<Value> = (shell.dump()["painted"].as_array().into_iter().flatten())
        .filter(|id| id.as_str().is_some_and(|id| id.starts_with("tooltip:")))
        .cloned()
        .collect();
    j.guard(
        "a hover shows the thumbnail's name, and a click before it shows leaves the picture clear",
        hovered && over.is_empty(),
        json!({ "hovered": hovered, "over": over }),
    );
    let arrows = painted(&shell.dump(), "image-lightbox-prev")
        && painted(&shell.dump(), "image-lightbox-next");
    let prev = shell.click("image-lightbox-prev") && shell.wait(SETTLE, |d| at(d, 0)).0;
    let next = shell.click("image-lightbox-next") && shell.wait(SETTLE, |d| at(d, 1)).0;
    shell.key("left");
    let back = shell.wait(SETTLE, |d| at(d, 0)).0;
    shell.key("right");
    let forward = shell.wait(SETTLE, |d| at(d, 1)).0;
    shell.key("escape");
    let gallery_closed = shell.wait(SETTLE, |d| !painted(d, "image-lightbox")).0;
    j.guard(
        "the lightbox opens on the clicked thumbnail, prev, next, Left and Right move its counter, and Escape closes it",
        opened_at && arrows && prev && next && back && forward && gallery_closed,
        json!({ "opened": opened_at, "arrows": arrows, "prev": prev, "next": next, "left": back, "right": forward, "closed": gallery_closed }),
    );

    j.step("Shift-Tab from a thumbnail moves to the one before it, and from the first one leaves the thumbnails");
    shell.key("shift-tab");
    shell.key("enter");
    let to_first = shell.wait(SETTLE, |d| at(d, 0)).0;
    shell.key("escape");
    let first_closed = shell.wait(SETTLE, |d| !painted(d, "image-lightbox")).0;
    shell.key("shift-tab");
    shell.key("tab");
    shell.key("enter");
    let left_and_back = shell.wait(SETTLE, |d| at(d, 0)).0;
    shell.key("escape");
    let back_closed = shell.wait(SETTLE, |d| !painted(d, "image-lightbox")).0;
    j.guard(
        "after Escape returns focus to thumbnail 2, Shift-Tab and Enter open thumbnail 1; Shift-Tab from thumbnail 1 leaves the strip, so Tab and Enter open thumbnail 1 again",
        to_first && first_closed && left_and_back && back_closed,
        json!({ "toFirst": to_first, "firstClosed": first_closed, "leftAndBack": left_and_back, "backClosed": back_closed }),
    );

    j.step("an image too large to preview says so, offers no Open externally, and a click does nothing");
    let huge_chip = format!("image:{huge_row}:{huge}");
    let (too_large, d) = shell.wait(SETTLE, |d| {
        image(d, &huge)["reason"] == "tooLarge" && painted(d, &huge_chip)
    });
    let says_so = image(&d, &huge)["label"]
        .as_str()
        .is_some_and(|label| label.starts_with("Image too large to preview"));
    let no_external = !painted(&d, &format!("{huge_chip}#external"));
    let retries_before = d["session"]["imageRetries"].clone();
    let opens_before = opened_paths(&d, &huge);
    shell.click(&huge_chip);
    let (_, d) = shell.wait(Duration::from_millis(500), |_| false);
    let quiet = opened_paths(&d, &huge) == opens_before
        && d["session"]["imageRetries"] == retries_before
        && image(&d, &huge)["reason"] == "tooLarge";
    j.guard(
        "the too-large chip says the image is too large, shows no Open externally, and a click neither opens nor retries",
        too_large && says_so && no_external && quiet,
        json!({ "tooLarge": too_large, "saysSo": says_so, "noExternal": no_external, "quiet": quiet }),
    );

    j.step("any WebP, animated or still, fails its chip as unsupported and the app keeps running");
    let webp_chip = format!("image:{webp_row}:{webp}");
    let still_chip = format!("image:{still_row}:{still}");
    let (failed, d) = shell.wait(SETTLE, |d| {
        [(&webp, &webp_chip), (&still, &still_chip)]
            .iter()
            .all(|(path, chip)| image(d, path)["state"] == "failed" && painted(d, chip))
    });
    let reasons = [&webp, &still].map(|path| image(&d, path)["reason"].clone());
    let (alive, _) = shell.wait(SETTLE, |d| image(d, &shot)["state"] == "shown");
    j.guard(
        "both the animated WebP that crashed a decoder and a still lossy WebP are refused as unsupported without decoding, and the transcript still answers",
        failed && reasons.iter().all(|r| r == "unsupported") && alive,
        json!({ "failed": failed, "reasons": reasons, "alive": alive }),
    );

    j.step("a CMYK JPEG shows as an image at its own size");
    let cmyk_card = format!("image:{cmyk_row}:{cmyk}");
    let (cmyk_shown, d) = shell.wait(SETTLE, |d| {
        image(d, &cmyk)["state"] == "shown" && painted(d, &format!("{cmyk_card}#preview"))
    });
    let cmyk_size = image(&d, &cmyk)["width"] == 96 && image(&d, &cmyk)["height"] == 64;
    j.guard(
        "the CMYK JPEG decodes and its preview is painted at 96 by 64",
        cmyk_shown && cmyk_size,
        json!({ "shown": cmyk_shown, "size": cmyk_size }),
    );

    j.step("a lightbox whose full image fails leaves the painted preview card in place");
    std::fs::remove_file(&shot).expect("remove the screenshot");
    let boxed = shell.click(&preview) && shell.wait(SETTLE, |d| painted(d, "image-lightbox")).0;
    let (full_failed, _) = shell.wait(SETTLE, |d| image(d, &shot)["fullFailure"] == "missing");
    shell.key("escape");
    let (kept, d) = shell.wait(SETTLE, |d| {
        !painted(d, "image-lightbox") && painted(d, &preview)
    });
    let still_shown = image(&d, &shot)["state"] == "shown";
    std::fs::write(&shot, SHOT).expect("restore the screenshot");
    let full_cached = |d: &Value| {
        image(d, &shot)["cached"]
            .as_array()
            .is_some_and(|tiers| tiers.iter().any(|tier| tier == "full"))
    };
    let reopened = shell.click(&preview) && shell.wait(SETTLE, |d| painted(d, "image-lightbox")).0;
    let (retried, _) = shell.wait(SETTLE, |d| {
        full_cached(d) && image(d, &shot)["fullFailure"].is_null()
    });
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "image-lightbox"));
    j.guard(
        "the lightbox's full read fails as missing while the card keeps its preview painted, and reopening it once the file is back loads the full image",
        boxed && full_failed && kept && still_shown && reopened && retried,
        json!({ "lightbox": boxed, "fullFailed": full_failed, "kept": kept, "shown": still_shown, "reopened": reopened, "retried": retried }),
    );

    j.step("a session tab out of view stops pinning its images, and paints them again when shown");
    let pinned = |d: &Value| d["imageCache"]["pinned"].as_u64().unwrap_or(0);
    let (held, _) = shell.wait(SETTLE, |d| pinned(d) > 0);
    shell.seed_doc_tab(&ws, &[]);
    let (released, d) = shell.wait(SETTLE, |d| {
        !painted(d, &preview) && d["imageCache"]["pinned"] == 0
    });
    let still_cached = d["imageCache"]["entries"].as_u64().unwrap_or(0) > 0;
    let back = shell.open_session(&ws, &session.id, SETTLE);
    let (repainted, _) = shell.wait(SETTLE, |d| painted(d, &preview) && pinned(d) > 0);
    j.guard(
        "the shown tab pins its images, a hidden one pins none though its images stay cached, and coming back pins them again",
        held && released && still_cached && back && repainted,
        json!({ "held": held, "released": released, "cached": still_cached, "back": back, "repainted": repainted }),
    );

    j.step("an image pasted into the composer shows a thumbnail in the tray, then inline in the sent message, read through the server");
    let pasted = shots.join("pasted.png").display().to_string();
    std::fs::write(&pasted, SHOT).expect("write the pasted image");
    shell.ask(json!({ "op": "clipboard", "image": pasted }));
    let paste = shell.ask(json!({ "op": "paste" }));
    let (attached, d) = shell.wait(SETTLE, |d| {
        d["session"]["composer"]["attachments"]
            .as_array()
            .is_some_and(|a| a.len() == 1)
    });
    let stored = d["session"]["composer"]["attachments"][0]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let (tray_thumb, _) = shell.wait(SETTLE, |d| {
        painted(d, &format!("attachment-thumb:{stored}"))
    });
    j.guard(
        "the tray chip paints a thumbnail decoded from the pasted bytes",
        tray_thumb,
        json!({ "thumb": tray_thumb }),
    );
    shell.click("composer:input");
    shell.type_text("E2E_PASTED");
    shell.key("enter");
    let (sent_shown, d) = shell.wait(SETTLE, |d| {
        image(d, &stored)["state"] == "shown"
            && row_of(d, "user", "E2E_PASTED")
                .is_some_and(|row| painted(d, &format!("image:{row}:{stored}#thumb")))
    });
    let row = row_of(&d, "user", "E2E_PASTED").unwrap_or_default();
    let mut height =
        |id: String| shell.ask(json!({ "op": "find", "id": id }))["bounds"]["h"].as_f64();
    let measured = height(format!("image:{row}:{stored}#thumb"));
    let snug = measured.is_some_and(|thumb| (93.5..=96.5).contains(&thumb));
    let own_size = image(&d, &stored)["width"] == SHOT_SIZE.0 as u64
        && image(&d, &stored)["height"] == SHOT_SIZE.1 as u64;
    j.guard(
        "the paste attaches the image, and the sent message paints a 96px thumbnail from the server's read of the image at its own size",
        paste["attached"] == true && attached && sent_shown && own_size && snug,
        json!({ "attached": attached, "shown": sent_shown, "ownSize": own_size, "snug": snug }),
    );

    j.step("an image dropped under a macOS screenshot name shows as a thumbnail in its sent message, and again after the app restarts");
    let screenshot = shots.join("Screenshot 2026-12-16 at 10.32.45 AM.png");
    std::fs::write(&screenshot, SHOT).expect("write the dropped screenshot");
    shell.click("composer:input");
    let drop = shell.ask(json!({ "op": "drop", "id": "composer:input", "paths": [screenshot] }));
    let (attached, d) = shell.wait(SETTLE, |d| {
        d["session"]["composer"]["attachments"]
            .as_array()
            .is_some_and(|a| a.len() == 1)
    });
    let stored = d["session"]["composer"]["attachments"][0]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    shell.click("composer:input");
    shell.type_text("E2E_DROPPED");
    shell.key("enter");
    let shown_in_sent = |d: &Value| {
        image(d, &stored)["state"] == "shown"
            && row_of(d, "user", "E2E_DROPPED")
                .is_some_and(|row| painted(d, &format!("image:{row}:{stored}#thumb")))
    };
    let (sent_shown, _) = shell.wait(SETTLE, shown_in_sent);
    shell.quit();
    let mut shell = Shell::open_with(&io, &sandbox, "proxy-2", None);
    shell.resize(1400., 1800.);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let reopened = shell.open_session(&ws, &session.id, SETTLE);
    let (restored, _) = shell.wait(SETTLE, shown_in_sent);
    j.guard(
        "the dropped screenshot is read by the server for its own message, before and after a restart folds the session from its log",
        drop["ok"] == true && attached && sent_shown && reopened && restored,
        json!({ "attached": attached, "shown": sent_shown, "reopened": reopened, "restored": restored }),
    );

    j.step("the server refuses an image the session never named");
    let answer =
        io.handle()
            .block_on(client.read_session_image(session.id.clone(), unnamed.clone(), None));
    let refused = matches!(answer, Ok(SessionImage::Unreferenced));
    j.guard(
        "read_session_image answers unreferenced for a path absent from the session's log",
        refused,
        json!({ "refused": refused }),
    );

    shell.quit();
    j.finish();
}

struct Solid {
    png: &'static [u8],
    hex: &'static str,
}

const RED: Solid = Solid {
    png: include_bytes!("../fixtures/images/solid-red.png"),
    hex: "c81e1e",
};
const BLUE: Solid = Solid {
    png: include_bytes!("../fixtures/images/solid-blue.png"),
    hex: "1e3cc8",
};
const GREEN: Solid = Solid {
    png: include_bytes!("../fixtures/images/solid-green.png"),
    hex: "14a03c",
};
const GOLD: Solid = Solid {
    png: include_bytes!("../fixtures/images/solid-gold.png"),
    hex: "dcaa14",
};

fn read_lines(id: &str, path: &str) -> String {
    let call = json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [
            { "type": "tool_use", "id": id, "name": "Read", "input": { "file_path": path } },
        ] },
        "session_id": "{sid}",
    });
    let result = json!({
        "type": "user",
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": id, "content": "", "is_error": false },
        ] },
        "session_id": "{sid}",
    });
    format!("{call}\n{result}\n")
}

struct ClaudeLog(PathBuf);

impl ClaudeLog {
    fn keep(&self, id: &str, path: &str, png: &[u8]) {
        let data = B64.encode(png);
        let call = json!({
            "parentUuid": "p", "isSidechain": false, "type": "assistant",
            "message": { "role": "assistant", "content": [
                { "type": "tool_use", "id": id, "name": "Read", "input": { "file_path": path } },
            ] },
        });
        let line = json!({
            "parentUuid": "p", "isSidechain": false, "type": "user",
            "message": { "role": "user", "content": [{
                "tool_use_id": id, "type": "tool_result", "content": [{
                    "type": "image",
                    "source": { "type": "base64", "data": data, "media_type": "image/png" },
                }],
            }] },
            "toolUseResult": { "type": "image", "file": { "base64": data, "type": "image/png" } },
        });
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .expect("open the claude log");
        writeln!(file, "{call}\n{line}").expect("write the claude log");
    }
}

fn thumbs_of(shell: &mut Shell, path: &str) -> Vec<String> {
    let dump = shell.dump();
    let mut found: Vec<(i64, i64, String)> = dump["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| id.starts_with("image:") && id.contains(path) && id.ends_with("#thumb"))
        .map(str::to_string)
        .collect::<Vec<_>>()
        .into_iter()
        .filter_map(|id| {
            let at = shell.bounds_of(&id)?.origin;
            Some((f32::from(at.y) as i64, f32::from(at.x) as i64, id))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, _, id)| id).collect()
}

fn entry<'a>(dump: &'a Value, path: &str, read: &str) -> &'a Value {
    let all = dump["session"]["images"].as_array();
    let of = |own: bool| {
        all.into_iter().flatten().find(|i| {
            i["path"] == path
                && match own {
                    true => i["read"] == read,
                    false => i["read"].is_null(),
                }
        })
    };
    of(true).or_else(|| of(false)).unwrap_or(&Value::Null)
}

fn color<'a>(dump: &'a Value, path: &str, read: &str, tier: &str) -> &'a str {
    entry(dump, path, read)["colors"][tier]
        .as_str()
        .unwrap_or("none")
}

fn open_thumb(shell: &mut Shell, thumb: &str, path: &str, read: &str) -> (String, String) {
    shell.click(thumb);
    let (_, d) = shell.wait(SETTLE, |d| {
        painted(d, "image-lightbox")
            && (color(d, path, read, "full") != "none"
                || !entry(d, path, read)["fullFailure"].is_null())
    });
    let seen = (
        color(&d, path, read, "thumb").to_string(),
        color(&d, path, read, "full").to_string(),
    );
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "image-lightbox"));
    seen
}

fn reply_line(id: &str, text: &str) -> String {
    json!({
        "type": "assistant",
        "message": { "id": id, "role": "assistant", "content": [{ "type": "text", "text": text }] },
        "session_id": "{sid}",
    })
    .to_string()
        + "\n"
}

fn opened_files(dump: &Value) -> Vec<String> {
    dump["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["op"] == "openPath")
        .filter_map(|e| e["path"].as_str().map(str::to_string))
        .collect()
}

fn opened_from_lightbox(shell: &mut Shell, thumb: &str) -> Option<PathBuf> {
    let before = opened_files(&shell.dump()).len();
    shell.click(thumb);
    shell.wait(SETTLE, |d| painted(d, "image-lightbox-external"));
    shell.click("image-lightbox-external");
    let (_, d) = shell.wait(SETTLE, |d| {
        opened_files(d).len() > before || !d["shell"]["toast"].is_null()
    });
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "image-lightbox"));
    opened_files(&d).into_iter().nth(before).map(PathBuf::from)
}

fn drop_temp_copy(copy: &std::path::Path) {
    let dir = copy.parent().expect("a temp copy sits in its own dir");
    let base = dir.parent().and_then(|base| base.file_name());
    assert_eq!(base, Some(std::ffi::OsStr::new("hyprlayer-images")));
    std::fs::remove_file(copy).expect("remove the temp copy");
    std::fs::remove_dir(dir).expect("remove the temp copy's dir");
}

fn turn(shell: &mut Shell, sandbox: &Sandbox, marker: &str, script: &str) {
    goal_stub::control(sandbox, "script", script);
    shell.click("composer:input");
    shell.type_text(marker);
    shell.key("enter");
    shell.wait(SETTLE, |d| row_of(d, "user", marker).is_some());
}

#[test]
fn gpui_session_images_kept() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_session_images_kept", &sandbox);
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
    j.alias(shots.display().to_string(), "$SHOTS");
    let (session, _, stream, events) = io
        .handle()
        .block_on(client.start_stage_session_stream(
            ws.clone(),
            Stage::General,
            "look at the shots".into(),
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
    let provider = io.handle().block_on(async {
        loop {
            let rows = client.list_sessions(ws.clone()).await.expect("sessions");
            match rows.into_iter().find_map(|row| row.provider_session_id) {
                Some(id) => return id,
                None => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    });
    let _ = io.handle().block_on(client.cancel_stream(stream));
    drop(events);
    let logs = sandbox.home.join(".claude").join("projects").join("e2e");
    std::fs::create_dir_all(&logs).expect("create the claude logs dir");
    let log = ClaudeLog(logs.join(format!("{provider}.jsonl")));

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1400., 3000.);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.open_session(&ws, &session.id, SETTLE);

    j.step("an agent reads an image, overwrites the file with another one and reads it again: each card shows and opens its own picture");
    let shot = shots.join("_t.png").display().to_string();
    let write = |path: &str, color: Solid| std::fs::write(path, color.png).expect("write a shot");
    write(&shot, RED);
    log.keep("toolu_red", &shot, RED.png);
    turn(
        &mut shell,
        &sandbox,
        "E2E_READ_ONE",
        &read_lines("toolu_red", &shot),
    );
    let (first, _) = shell.wait(SETTLE, |d| color(d, &shot, "toolu_red", "thumb") == RED.hex);
    write(&shot, BLUE);
    log.keep("toolu_blue", &shot, BLUE.png);
    turn(
        &mut shell,
        &sandbox,
        "E2E_READ_TWO",
        &read_lines("toolu_blue", &shot),
    );
    shell.wait(SETTLE, |d| {
        color(d, &shot, "toolu_blue", "thumb") == BLUE.hex
    });
    let thumbs = thumbs_of(&mut shell, &shot);
    let reads = ["toolu_red", "toolu_blue"];
    let seen: Vec<(String, String)> = thumbs
        .iter()
        .zip(reads)
        .map(|(thumb, read)| open_thumb(&mut shell, thumb, &shot, read))
        .collect();
    let own = |color: Solid| (color.hex.to_string(), color.hex.to_string());
    j.guard(
        "the first card is red and opens red, the second is blue and opens blue",
        first && seen == [own(RED), own(BLUE)],
        json!({ "first": first, "seen": seen }),
    );

    j.step("two reads of one path in one step show two pictures");
    let pair = shots.join("pair.png").display().to_string();
    write(&pair, GOLD);
    log.keep("toolu_green", &pair, GREEN.png);
    log.keep("toolu_gold", &pair, GOLD.png);
    let both = read_lines("toolu_green", &pair) + &read_lines("toolu_gold", &pair);
    turn(&mut shell, &sandbox, "E2E_READ_PAIR", &both);
    shell.wait(SETTLE, |d| {
        color(d, &pair, "toolu_green", "thumb") == GREEN.hex
            && color(d, &pair, "toolu_gold", "thumb") == GOLD.hex
    });
    let pair_thumbs = thumbs_of(&mut shell, &pair);
    let pair_reads = ["toolu_green", "toolu_gold"];
    let pair_seen: Vec<(String, String)> = pair_thumbs
        .iter()
        .zip(pair_reads)
        .map(|(thumb, read)| open_thumb(&mut shell, thumb, &pair, read))
        .collect();
    j.guard(
        "the group shows a green and a gold thumbnail, and each opens its own picture",
        pair_seen == [own(GREEN), own(GOLD)],
        json!({ "seen": pair_seen }),
    );

    j.step("Open externally opens the file while it still holds the picture shown, and a copy of the picture once it does not");
    let current = opened_from_lightbox(&mut shell, &thumbs[1]);
    let earlier = opened_from_lightbox(&mut shell, &thumbs[0]);
    let copy = earlier.filter(|path| path.display().to_string() != shot);
    let holds_red =
        (copy.as_ref()).is_some_and(|copy| std::fs::read(copy).is_ok_and(|held| held == RED.png));
    if let Some(copy) = &copy {
        drop_temp_copy(copy);
    }
    let real = current.is_some_and(|path| path.display().to_string() == shot);
    j.guard(
        "the blue picture opens the file itself, and the red one opens a copy that holds red",
        real && holds_red,
        json!({ "file": real, "copy": holds_red }),
    );

    j.step("a picture the agent saw scaled down: Open externally opens the file while it is as the agent read it, with the server gone too, and the copy once it changed");
    let scaled = shots.join("scaled.png").display().to_string();
    std::fs::write(&scaled, SHOT).expect("write the full-size shot");
    log.keep("toolu_scaled", &scaled, GREEN.png);
    turn(
        &mut shell,
        &sandbox,
        "E2E_READ_SCALED",
        &read_lines("toolu_scaled", &scaled),
    );
    shell.wait(SETTLE, |d| {
        color(d, &scaled, "toolu_scaled", "thumb") == GREEN.hex
    });
    let scaled_thumb = thumbs_of(&mut shell, &scaled).remove(0);
    let is = |opened: Option<PathBuf>, file: &str| {
        opened.is_some_and(|path| path.display().to_string() == file)
    };
    let unchanged = is(opened_from_lightbox(&mut shell, &scaled_thumb), &scaled);
    shell.link().cut(true);
    shell.wait(SETTLE, |d| d["connection"]["state"] == "lost");
    let unchanged_offline = is(opened_from_lightbox(&mut shell, &scaled_thumb), &scaled);
    write(&scaled, BLUE);
    let changed_offline = is(opened_from_lightbox(&mut shell, &scaled_thumb), &scaled);
    let gone = format!("{scaled}.gone");
    std::fs::rename(&scaled, &gone).expect("move the shot away");
    let nothing = opened_from_lightbox(&mut shell, &scaled_thumb).is_none();
    let said = shell.dump()["shell"]["toast"]["message"].clone();
    std::fs::rename(&gone, &scaled).expect("move the shot back");
    shell.link().cut(false);
    shell.wait(SETTLE, |d| {
        d["connection"]["state"] == "connected" && d["shell"]["toast"].is_null()
    });
    let copy = opened_from_lightbox(&mut shell, &scaled_thumb)
        .filter(|path| path.display().to_string() != scaled);
    let holds_seen =
        (copy.as_ref()).is_some_and(|copy| std::fs::read(copy).is_ok_and(|held| held == GREEN.png));
    if let Some(copy) = &copy {
        drop_temp_copy(copy);
    }
    j.guard(
        "unchanged it opens the file, connected or not; changed it opens the picture seen, or the file when that cannot be fetched; with neither it says so",
        unchanged && unchanged_offline && changed_offline && nothing && !said.is_null() && holds_seen,
        json!({
            "unchanged": unchanged,
            "unchangedOffline": unchanged_offline,
            "changedOffline": changed_offline,
            "goneOffline": { "opened": !nothing, "said": said },
            "changed": holds_seen,
        }),
    );

    j.step("the cards keep their pictures after the file is deleted, and after the app restarts");
    std::fs::remove_file(&shot).expect("delete the shot");
    let see_both = |shell: &mut Shell| -> Vec<(String, String)> {
        shell.wait(SETTLE, |d| {
            color(d, &shot, "toolu_red", "thumb") == RED.hex
                && color(d, &shot, "toolu_blue", "thumb") == BLUE.hex
        });
        thumbs_of(shell, &shot)
            .iter()
            .zip(reads)
            .map(|(thumb, read)| open_thumb(shell, thumb, &shot, read))
            .collect()
    };
    let deleted = see_both(&mut shell);
    let mut shell = shell.reopen(&io, &sandbox);
    shell.resize(1400., 3000.);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.open_session(&ws, &session.id, SETTLE);
    let restarted = see_both(&mut shell);
    j.guard(
        "red opens red and blue opens blue with no file, before and after the restart",
        deleted == [own(RED), own(BLUE)] && restarted == [own(RED), own(BLUE)],
        json!({ "deleted": deleted, "restarted": restarted }),
    );

    j.step("a read whose picture was not kept shows the file: once the file changes, opening it brings the thumbnail along");
    let lost = shots.join("lost.png").display().to_string();
    write(&lost, RED);
    turn(
        &mut shell,
        &sandbox,
        "E2E_READ_LOST",
        &read_lines("toolu_lost", &lost),
    );
    let (lost_shown, _) = shell.wait(SETTLE, |d| {
        color(d, &lost, "toolu_lost", "thumb") == RED.hex
    });
    write(&lost, BLUE);
    let lost_thumbs = thumbs_of(&mut shell, &lost);
    let lost_seen: Vec<(String, String)> = lost_thumbs
        .iter()
        .map(|thumb| open_thumb(&mut shell, thumb, &lost, "toolu_lost"))
        .collect();
    j.guard(
        "the thumbnail loads red, and after the overwrite both it and the opened view are blue",
        lost_shown && lost_seen == [own(BLUE)],
        json!({ "loaded": lost_shown, "seen": lost_seen }),
    );

    j.step("a repeated tool id shows its picture while every copy agrees, and the file when they differ");
    let twin = shots.join("twin.png").display().to_string();
    write(&twin, BLUE);
    log.keep("toolu_copied", &twin, GREEN.png);
    log.keep("toolu_copied", &twin, GREEN.png);
    log.keep("toolu_reused", &twin, GREEN.png);
    log.keep("toolu_reused", &twin, GOLD.png);
    let twins = read_lines("toolu_copied", &twin) + &read_lines("toolu_reused", &twin);
    turn(&mut shell, &sandbox, "E2E_READ_TWIN", &twins);
    let (agreed, _) = shell.wait(SETTLE, |d| {
        color(d, &twin, "toolu_copied", "thumb") == GREEN.hex
            && color(d, &twin, "toolu_reused", "thumb") == BLUE.hex
    });
    j.guard(
        "the agreeing copies show green, and the reused id shows the file, never another call's picture",
        agreed,
        json!({ "agreed": agreed }),
    );

    j.step("a tool id used for two files never shows one file's picture on the other's card");
    let owner = shots.join("owner.png").display().to_string();
    let other = shots.join("other.png").display().to_string();
    write(&owner, RED);
    write(&other, BLUE);
    log.keep("toolu_twice", &owner, GREEN.png);
    for (marker, path) in [("E2E_READ_OWNER", &owner), ("E2E_READ_OTHER", &other)] {
        turn(
            &mut shell,
            &sandbox,
            marker,
            &read_lines("toolu_twice", path),
        );
        shell.wait(SETTLE, |d| color(d, path, "toolu_twice", "thumb") != "none");
    }
    let d = shell.dump();
    let shown = [&owner, &other].map(|path| color(&d, path, "toolu_twice", "thumb").to_string());
    j.guard(
        "the file with a kept picture shows it, and the other shows its own file",
        shown == [GREEN.hex, BLUE.hex],
        json!({ "shown": shown }),
    );

    j.step("a picture named in a reply follows its file when it is opened, and when a later reply names it again");
    let named = shots.join("named.png").display().to_string();
    write(&named, GREEN);
    let says = |n: u8| {
        reply_line(
            &format!("msg_named_{n}"),
            &format!("Take {n}: ![shot]({named})"),
        )
    };
    turn(&mut shell, &sandbox, "E2E_NAMED_ONE", &says(1));
    let (named_shown, d) = shell.wait(SETTLE, |d| {
        color(d, &named, "", "preview") == GREEN.hex && reply_row(d, "Take 1").is_some()
    });
    let row = reply_row(&d, "Take 1").unwrap_or_default();
    let preview = format!("image:{row}:{named}#preview");
    write(&named, GOLD);
    shell.wait(SETTLE, |d| painted(d, &preview));
    shell.click(&preview);
    let (followed, _) = shell.wait(SETTLE, |d| {
        color(d, &named, "", "full") == GOLD.hex && color(d, &named, "", "preview") == GOLD.hex
    });
    shell.key("escape");
    shell.wait(SETTLE, |d| !painted(d, "image-lightbox"));
    write(&named, RED);
    turn(&mut shell, &sandbox, "E2E_NAMED_TWO", &says(2));
    let (renamed, _) = shell.wait(SETTLE, |d| {
        reply_row(d, "Take 2").is_some() && color(d, &named, "", "preview") == RED.hex
    });
    goal_stub::clear(&sandbox, "script");
    j.guard(
        "the green preview and its opened view both turn gold on open, and the next reply that names it shows the file as it is then",
        named_shown && followed && renamed,
        json!({ "shown": named_shown, "followed": followed, "renamed": renamed }),
    );

    j.step("the server gives a picture only for a read this session made");
    let unknown = io.handle().block_on(client.read_tool_image(
        session.id.clone(),
        "toolu_other".into(),
        None,
        None,
    ));
    let refused = matches!(unknown, Ok(SessionImage::Unreferenced));
    let absent = io.handle().block_on(client.read_tool_image(
        session.id.clone(),
        "toolu_lost".into(),
        None,
        None,
    ));
    let missing = matches!(absent, Ok(SessionImage::Missing));
    j.guard(
        "an unknown tool call is unreferenced, and a read with no kept picture is missing",
        refused && missing,
        json!({ "refused": refused, "missing": missing }),
    );

    j.step(
        "against a server from before kept pictures, a thumbnail and its opened view still agree",
    );
    write(&shot, GREEN);
    shell.link().hide_features(&["tool_images"]);
    let mut shell = shell.reopen(&io, &sandbox);
    shell.resize(1400., 3000.);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.open_session(&ws, &session.id, SETTLE);
    let (old_loaded, _) = shell.wait(SETTLE, |d| {
        color(d, &shot, "toolu_red", "thumb") == GREEN.hex
    });
    write(&shot, GOLD);
    let old_seen: Vec<(String, String)> = thumbs_of(&mut shell, &shot)
        .iter()
        .map(|thumb| open_thumb(&mut shell, thumb, &shot, "toolu_red"))
        .collect();
    j.guard(
        "both cards show the file, and after it changes each thumbnail and opened view show it as it is now",
        old_loaded && old_seen == [own(GOLD), own(GOLD)],
        json!({ "loaded": old_loaded, "seen": old_seen }),
    );
    shell.quit();

    j.step("on a remote host, Open externally gets the file at full size while it is as the agent read it, and the picture the agent saw once it changed or is too large to send");
    let relay = env!("CARGO_BIN_EXE_relay_ssh");
    let ssh = Ssh::new(relayed_ssh(&sandbox, relay, "far", "Host *\n"));
    let mut shell = Shell::open_as(&io, &sandbox, "far", |c| Config {
        target: Target::Remote(Host {
            destination: "build@box".into(),
            label: "Build box".into(),
        }),
        ssh,
        ..c
    });
    shell.resize(1400., 3000.);
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    shell.open_session(&ws, &session.id, SETTLE);
    let far = shots.join("far.png").display().to_string();
    let vast = shots.join("vast.png").display().to_string();
    std::fs::write(&far, SHOT).expect("write the full-size shot");
    let padded = [SHOT, &vec![0; 11 * 1024 * 1024]].concat();
    std::fs::write(&vast, padded).expect("write a shot over the limit");
    log.keep("toolu_far", &far, GREEN.png);
    log.keep("toolu_vast", &vast, GOLD.png);
    let reads = read_lines("toolu_far", &far) + &read_lines("toolu_vast", &vast);
    turn(&mut shell, &sandbox, "E2E_READ_FAR", &reads);
    shell.wait(SETTLE, |d| {
        color(d, &far, "toolu_far", "thumb") == GREEN.hex
            && color(d, &vast, "toolu_vast", "thumb") == GOLD.hex
    });
    let far_thumb = thumbs_of(&mut shell, &far).remove(0);
    let vast_thumb = thumbs_of(&mut shell, &vast).remove(0);
    let viewed = open_thumb(&mut shell, &far_thumb, &far, "toolu_far");
    let mut holds = |thumb: &str| {
        let copy = opened_from_lightbox(&mut shell, thumb)?;
        let held = std::fs::read(&copy).expect("read the temp copy");
        drop_temp_copy(&copy);
        Some(match &*held {
            held if held == SHOT => "the file",
            held if held == GREEN.png || held == GOLD.png => "the picture the agent saw",
            _ => "something else",
        })
    };
    let unchanged = holds(&far_thumb);
    let too_large = holds(&vast_thumb);
    write(&far, BLUE);
    let changed = holds(&far_thumb);
    let seen = Some("the picture the agent saw");
    j.guard(
        "the card and its opened view show the picture the agent saw, and the copy opened holds the unchanged file, or that picture",
        viewed == own(GREEN) && unchanged == Some("the file") && too_large == seen && changed == seen,
        json!({ "viewed": viewed, "unchanged": unchanged, "tooLarge": too_large, "changed": changed }),
    );

    shell.quit();
    j.finish();
}
