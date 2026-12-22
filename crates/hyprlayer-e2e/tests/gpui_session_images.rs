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
    let opened_at = shell.click(&thumbs[1])
        && shell
            .wait(SETTLE, |d| painted(d, "image-lightbox") && at(d, 1))
            .0;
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
