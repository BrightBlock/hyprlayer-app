//! The app around the root view: the window and its saved bounds, the macOS menu, the window
//! class, and quitting.

use std::path::Path;

use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Decorations, Edges, Entity, KeyBinding, Menu, MenuItem,
    OsAction, Pixels, PlatformDisplay, Size, SystemMenuType, TitlebarOptions, Window, WindowBounds,
    WindowHandle, WindowOptions, actions, point, px, size,
};
use gpui_component::{Root, TitleBar};
use hyprlayer_client::geometry::{
    self, DEFAULT_H, DEFAULT_W, MIN_H, MIN_W, MonitorDesc, SavedWindow,
};
use hyprlayer_client::supervisor;
use hyprlayer_server::APP_IDENTIFIER;
use hyprlayer_ui::art::Assets;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::config::Config;
use crate::desktop::Desktop;
use crate::features::system::{CopyDiagnostics, Quit, RevealLogs};
use crate::io::Io;
use crate::single_instance::Guard;

actions!(
    hyprlayer,
    [Hide, HideOthers, ShowAll, Minimize, Zoom, ToggleFullScreen]
);

const WINDOW_STATE: &str = "native-window.json";

/// A compositor rule or launcher's `StartupWMClass` tells the builds apart. A throwaway profile
/// gets `Hyprlayer-Debug-<suffix>`, so one verify run's window rule catches neither the user's
/// windows nor another run's.
pub fn app_id(identifier: &str) -> String {
    match identifier.strip_prefix(APP_IDENTIFIER) {
        Some("") => "Hyprlayer".to_string(),
        Some(".dev") => "Hyprlayer-Dev".to_string(),
        rest => rest.and_then(|rest| rest.strip_prefix('.')).map_or_else(
            || "Hyprlayer-Debug".to_string(),
            |run| format!("Hyprlayer-Debug-{run}"),
        ),
    }
}

/// What a window needs before it opens; the E2E tier calls it too.
pub fn init(cx: &mut App) {
    #[cfg(target_os = "macos")]
    unsmooth_fonts();
    if let Err(e) = hyprlayer_ui::fonts::register(cx) {
        log::error!("could not register the embedded fonts: {e}");
    }
    gpui_component::init(cx);
    hyprlayer_ui::select::init(cx);
    crate::idle::init(cx);
    cx.set_global(hyprlayer_ui::copy::Copier(std::rc::Rc::new(|text, cx| {
        crate::effects::run(crate::effects::Effect::Copy { text }, cx)
    })));
    crate::keymap::bind(cx);
    hyprlayer_ui::keys::init(crate::keymap::When::Review.context(), os_repeats, cx);
    crate::features::register(cx);
}

#[cfg(target_os = "macos")]
fn os_repeats() -> Option<bool> {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    const KEY_DOWN: usize = 10;
    unsafe extern "C" {
        static NSApp: *mut AnyObject;
    }
    // SAFETY: AppKit sets NSApp and its current event on the main thread, where GPUI dispatches keys.
    unsafe {
        let event: *mut AnyObject = msg_send![NSApp.as_ref()?, currentEvent];
        let event = event.as_ref()?;
        let kind: usize = msg_send![event, type];
        (kind == KEY_DOWN).then(|| msg_send![event, isARepeat])
    }
}

#[cfg(not(target_os = "macos"))]
fn os_repeats() -> Option<bool> {
    None
}

// WHY: a volatile `AppleFontSmoothing = 0` stops GPUI's glyph dilation; CoreGraphics only honours a persisted one.
#[cfg(target_os = "macos")]
fn unsmooth_fonts() {
    use core_foundation::base::TCFType as _;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    let defaults = CFDictionary::from_CFType_pairs(&[(
        CFString::new("AppleFontSmoothing").as_CFType(),
        CFNumber::from(0).as_CFType(),
    )]);
    // SAFETY: a CFDictionary is toll-free bridged to the NSDictionary `registerDefaults:` takes.
    unsafe {
        let standard: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
        let _: () = msg_send![
            standard,
            registerDefaults: defaults.as_concrete_TypeRef() as *const AnyObject
        ];
    }
}

pub fn run(config: Config, io: Io, instance: Guard, relaunch_args: Vec<String>) {
    let focus_requests = instance.serve(&io);
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            init(cx);
            #[cfg(any(debug_assertions, feature = "drive-bridge"))]
            if std::env::var_os("HYPRLAYER_REDUCE_MOTION").is_some_and(|v| v == "1") {
                cx.set_reduce_motion(true);
            }
            crate::effects::install(&config.identifier, cx);
            cx.set_global(crate::relaunch::Relaunch {
                args: relaunch_args.clone(),
            });
            bind(cx);
            let data = config.paths.data.clone();
            cx.on_app_quit(move |_| {
                crate::endpoint::remove(&data);
                async {}
            })
            .detach();
            cx.spawn(async move |cx| {
                let (window, desktop) = match open(config.clone(), io.clone(), cx).await {
                    Ok(opened) => opened,
                    Err(e) => {
                        log::error!("could not open the window: {e}");
                        cx.update(|cx| cx.quit());
                        return;
                    }
                };
                cx.update(|cx| {
                    follow_focus_requests(focus_requests, window, cx);
                    #[cfg(any(debug_assertions, feature = "drive-bridge"))]
                    crate::drive::serve(&config, window.into(), desktop, &io, cx);
                    #[cfg(not(any(debug_assertions, feature = "drive-bridge")))]
                    drop(desktop);
                    cx.activate(true);
                });
            })
            .detach();
        });
}

pub async fn open(
    config: Config,
    io: Io,
    cx: &mut AsyncApp,
) -> gpui::Result<(WindowHandle<Root>, Entity<Desktop>)> {
    let state = config.paths.config.join(WINDOW_STATE);
    let (bounds, min_size) = cx.update(|cx| {
        (
            restore(&state, cx),
            request_size(size(px(MIN_W as f32), px(MIN_H as f32)), cx),
        )
    });
    let options = WindowOptions {
        // The taskbar and Alt-Tab read it; macOS hides it under the transparent title bar.
        titlebar: Some(TitlebarOptions {
            title: Some("Hyprlayer".into()),
            traffic_light_position: Some(traffic_lights(1.0)),
            ..TitleBar::title_bar_options()
        }),
        window_bounds: Some(bounds),
        window_min_size: Some(min_size),
        app_id: Some(app_id(&config.identifier)),
        #[cfg(target_os = "macos")]
        show: false,
        #[cfg(target_os = "linux")]
        window_decorations: Some(gpui::WindowDecorations::Client),
        // The harness window is not focused; an inactive window would be held to 30 fps.
        #[cfg(feature = "perf-probe")]
        inactive_frame_interval: None,
        ..TitleBar::window_options()
    };
    let desktop = std::rc::Rc::new(std::cell::Cell::new(None));
    let built = desktop.clone();
    let window = cx
        .open_window(options, move |window, cx| {
            let view = cx.new(|cx| Desktop::new(config, io, window, cx));
            built.set(Some(view.clone()));
            cx.new(|cx| Root::new(view, window, cx))
        })
        .await?;
    #[cfg(target_os = "macos")]
    // WHY: showing after the first draw avoids an unpainted OS window frame before the saved theme installs.
    let _ = cx.update(|cx| window.update(cx, |_, window, _| window.activate_window()));
    // `cx.quit()` runs quit observers but no destructors, so `kill_on_drop` never ends a relay.
    cx.update(|cx| {
        cx.on_app_quit(move |cx| {
            let _ = window.update(cx, |_, window, _| save(&state, window));
            supervisor::stop_relays();
            async {}
        })
        .detach()
    });
    let desktop = desktop.take().expect("the window builds its root view");
    Ok((window, desktop))
}

fn follow_focus_requests(
    mut requests: UnboundedReceiver<()>,
    window: WindowHandle<Root>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while requests.recv().await.is_some() {
            log::info!("a later launch asked this window to come forward");
            let _ = cx.update(|cx| {
                cx.activate(true);
                window.update(cx, |_, window, _| window.activate_window())
            });
        }
    })
    .detach();
}

fn monitor(display: &dyn PlatformDisplay) -> MonitorDesc {
    let (b, v) = (display.bounds(), display.visible_bounds());
    let int = |p: gpui::Pixels| f32::from(p).round() as i32;
    let len = |p: gpui::Pixels| f32::from(p).round().max(0.0) as u32;
    MonitorDesc {
        x: int(b.origin.x),
        y: int(b.origin.y),
        w: len(b.size.width),
        h: len(b.size.height),
        work_x: int(v.origin.x),
        work_y: int(v.origin.y),
        work_w: len(v.size.width),
        work_h: len(v.size.height),
        // GPUI reports displays in logical pixels, and the saved bounds are logical too.
        scale: 1.0,
    }
}

/// `geometry::decide` over this client's own saved bounds.
fn restore(path: &Path, cx: &App) -> WindowBounds {
    let saved = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| geometry::parse_saved(&raw));
    let monitors: Vec<MonitorDesc> = cx.displays().iter().map(|d| monitor(&**d)).collect();
    let current = cx
        .primary_display()
        .map(|d| monitor(&*d))
        .or_else(|| monitors.first().copied());
    let Some(current) = current else {
        let fallback = request_size(size(px(DEFAULT_W as f32), px(DEFAULT_H as f32)), cx);
        return WindowBounds::Windowed(Bounds::centered(None, fallback, cx));
    };
    let plan = geometry::decide(
        saved, &monitors, current, MIN_W, MIN_H, DEFAULT_W, DEFAULT_H,
    );
    let (x, y, w, h) = plan.rect();
    let bounds = Bounds::new(
        point(px(x as f32), px(y as f32)),
        request_size(size(px(w as f32), px(h as f32)), cx),
    );
    if saved.is_some_and(|s| s.maximized) {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

/// gpui-component's `SHADOW_SIZE`: the shadow a client-decorated Linux window draws around its
/// frame, inside its own surface.
const LINUX_SHADOW: f32 = 20.0;

/// The size to ask for so the visible frame comes out `frame`. Wayland's first configure takes the
/// request as the frame and adds the shadow around it later; X11 sizes the whole surface, shadow
/// included, from the request.
fn request_size(frame: Size<Pixels>, cx: &App) -> Size<Pixels> {
    let shadow = match cx.compositor_name() {
        "X11" => px(2.0 * LINUX_SHADOW),
        _ => px(0.0),
    };
    size(frame.width + shadow, frame.height + shadow)
}

/// The visible frame: the window's bounds less the shadow `request_size` adds back. A maximized
/// window's bounds are its last windowed ones, which kept their shadow on every side.
fn frame_size(outer: Size<Pixels>, maximized: bool, window: &Window) -> Size<Pixels> {
    let sides = match window.window_decorations() {
        Decorations::Server => Edges::all(px(0.0)),
        Decorations::Client { .. } if maximized => {
            Edges::all(window.client_inset().unwrap_or_default())
        }
        Decorations::Client { .. } => gpui_component::window_paddings(window),
    };
    size(
        outer.width - sides.left - sides.right,
        outer.height - sides.top - sides.bottom,
    )
}

/// The origin is the window's own, which the platform takes back as it gave it; the size is the
/// visible frame's.
fn save(path: &Path, window: &Window) {
    let (bounds, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (b, false),
        WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, true),
    };
    let frame = frame_size(bounds.size, maximized, window);
    let int = |p: gpui::Pixels| f32::from(p).round() as i32;
    let (x, y) = (int(bounds.origin.x), int(bounds.origin.y));
    let saved = SavedWindow {
        width: int(frame.width).max(0) as u32,
        height: int(frame.height).max(0) as u32,
        x,
        y,
        prev_x: x,
        prev_y: y,
        maximized,
    };
    let file = json!({ "main": saved });
    if let Err(e) = std::fs::write(path, file.to_string()) {
        log::warn!(
            "could not save the window bounds to {}: {e}",
            path.display()
        );
    }
}

fn with_active_window(cx: &mut App, f: impl FnOnce(&mut Window)) {
    if let Some(window) = cx.active_window() {
        let _ = window.update(cx, |_, window, _| f(window));
    }
}

fn bind(cx: &mut App) {
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| with_active_window(cx, |w| w.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_active_window(cx, |w| w.zoom_window()));
    cx.on_action(|_: &ToggleFullScreen, cx| with_active_window(cx, |w| w.toggle_fullscreen()));
    if cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("alt-cmd-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
            KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        ]);
    }
    use gpui_component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
    cx.set_menus([
        Menu::new("Hyprlayer").items([
            MenuItem::action("Check for Updates…", crate::update::CheckForUpdates),
            MenuItem::action("Settings", crate::keymap::OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Hyprlayer", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Hyprlayer", Quit),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([MenuItem::action("Enter Full Screen", ToggleFullScreen)]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
        ]),
        Menu::new("Help").items([
            MenuItem::action("Reveal Logs", RevealLogs),
            MenuItem::action("Copy Diagnostics", CopyDiagnostics),
        ]),
    ]);
}

// WHY: AppKit grows its title bar container 20px per zoom step, so the lights' top moves 20px a step from 11.
pub fn traffic_lights(zoom: f32) -> gpui::Point<gpui::Pixels> {
    point(px(18.0 * zoom), px(11.0 + 20.0 * (zoom - 1.0)))
}
