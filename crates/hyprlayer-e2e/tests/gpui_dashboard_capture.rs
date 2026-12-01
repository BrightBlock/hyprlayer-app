//! A hand-run parity capture: Home over the thirty docs `scripts/graph-fixture.mjs --seed` writes,
//! drawn offscreen by the real Metal renderer, so a Mac without a screen-recording grant still gets
//! PNGs to set beside Tauri's. One PNG per theme, plus a hovered node, in
//! `target/parity/gpui_dashboard/`, beside the journey's own artifact. Run with `--run-ignored only`.
#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    px, size, AppContext as _, HeadlessAppContext, Modifiers, MouseMoveEvent, PlatformInput,
};
use gpui_component::Root;
use hyprlayer_core::index::indexer::ThoughtQuery;
use hyprlayer_desktop::appearance::ThemeMode;
use hyprlayer_desktop::desktop::Desktop;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::shell;
use hyprlayer_e2e::desktop::proxied_config;
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::plans::shared_thoughts;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value};
use hyprlayer_ui::track::Tracker;

/// Tauri's viewport in the parity run.
const WIDTH: f32 = 1280.0;
const HEIGHT: f32 = 800.0;
const THEMES: [(ThemeMode, &str); 6] = [
    (ThemeMode::Dark, "dark"),
    (ThemeMode::Light, "light"),
    (ThemeMode::Claude, "claude"),
    (ThemeMode::Cobalt, "cobalt"),
    (ThemeMode::Matrix, "matrix"),
    (ThemeMode::Solarized, "solarized"),
];

#[test]
#[ignore = "hand-run parity capture"]
fn gpui_dashboard_capture() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_dashboard_capture", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let shared = io
        .handle()
        .block_on(shared_thoughts(&mut j, &client, &project));
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let seeded = Command::new("node")
        .arg(root.join("scripts/graph-fixture.mjs"))
        .arg("--seed")
        .arg(&shared)
        .status()
        .expect("run node");
    assert!(seeded.success(), "seed the docs");
    let indexed = io.handle().block_on(async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let total = client
                .query_docs(ThoughtQuery::default())
                .await
                .map_or(0, |r| r.total);
            if total >= 31 || tokio::time::Instant::now() >= deadline {
                return total;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    assert!(
        indexed >= 31,
        "the server indexes the seed and its thirty docs"
    );

    let mut cx = HeadlessAppContext::with_platform(
        Arc::new(gpui_apple::AppleTextSystem::new()),
        Arc::new(hyprlayer_ui::icon::Assets),
        || {
            Ok(Some(Box::new(
                gpui_apple::metal_renderer::MetalHeadlessRenderer::new()?,
            )))
        },
    );
    cx.allow_parking();
    cx.update(shell::init);
    let config = proxied_config(&io, &sandbox);
    let mut desktop = None;
    let window = cx
        .open_window(size(px(WIDTH), px(HEIGHT)), |window, cx| {
            let view = cx.new(|cx| Desktop::new(config, io.clone(), window, cx));
            desktop = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("open the window");
    let desktop = desktop.expect("the window builds its root view");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        cx.run_until_parked();
        let d = cx.update(|cx| desktop.read(cx).dump(cx));
        let g = &d["shell"]["dashboard"]["graph"];
        if g["laidOut"] == Value::Bool(true) && g["nodes"].as_u64().unwrap_or(0) > 20 {
            break;
        }
        assert!(Instant::now() < deadline, "the graph lays out: {g}");
        std::thread::sleep(Duration::from_millis(50));
        cx.advance_clock(Duration::from_millis(50));
    }

    let out = root.join("target/parity/gpui_dashboard");
    std::fs::create_dir_all(&out).expect("create the capture dir");
    let capture = |cx: &mut HeadlessAppContext, name: &str| {
        cx.run_until_parked();
        let _ = cx.update_window(window.into(), |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let image = cx
            .capture_screenshot(window.into())
            .expect("render offscreen");
        let path = out.join(format!("{name}.png"));
        image.save(&path).expect("save the png");
        eprintln!("captured {}", path.display());
    };
    // Each node's centre in window pixels, to set beside the Tauri page's circles.
    capture(&mut cx, "home-os-light");
    let nodes: Vec<Value> = cx.update(|cx| {
        Tracker::ids(cx)
            .into_iter()
            .filter_map(|(id, b)| {
                let doc = id.strip_prefix("graph:node:")?.to_string();
                let c = b.center();
                Some(serde_json::json!({ "id": doc, "x": f32::from(c.x), "y": f32::from(c.y) }))
            })
            .collect()
    });
    std::fs::write(
        out.join("nodes.json"),
        serde_json::to_string_pretty(&nodes).expect("json"),
    )
    .expect("write the node centres");
    let nav = cx.update(|cx| desktop.read(cx).navigation.clone());
    for (mode, name) in THEMES {
        cx.update(|cx| nav.update(cx, |n, cx| n.set_appearance(|a| a.set_theme(mode), cx)));
        capture(&mut cx, &format!("home-{name}"));
    }
    cx.update(|cx| {
        nav.update(cx, |n, cx| {
            n.set_appearance(|a| a.set_theme(ThemeMode::Dark), cx)
        })
    });
    let hub = cx.update(|cx| {
        let d = desktop.read(cx).dump(cx);
        let id = d["shell"]["dashboard"]["graph"]["hub"]
            .as_str()
            .map(str::to_string);
        id.and_then(|id| Tracker::find(cx, &format!("graph:node:{id}")))
    });
    if let Some(bounds) = hub {
        let _ = cx.update_window(window.into(), |_, window, cx| {
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: bounds.center(),
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }),
                cx,
            );
        });
        // Past the 160 ms fade.
        for _ in 0..10 {
            cx.advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
        }
        capture(&mut cx, "home-dark-hub-hovered");
        let hub_at = (f32::from(bounds.center().x), f32::from(bounds.center().y));
        eprintln!("hub at {hub_at:?}");
    }
    drop(server);
}
