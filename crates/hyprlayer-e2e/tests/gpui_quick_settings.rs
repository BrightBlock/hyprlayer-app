//! Quick settings (`SettingsButton`, `SettingsPopover`) through the GPUI title bar: the gear and
//! ⌘, open it, Escape and an outside press close it, appearance restyles, the machine toggles
//! survive a relaunch, the server-backed rows land on an independent client, a failed save shows
//! its note until dismissed, another client's write shows up, links navigate or open the tour, and a dropped server closes
//! it for good. Needs `--features gpui`.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui::AssetSource as _;
use gpui_component::{IconName, IconNamed as _, Theme};
use hyprlayer_core::Harness;
use hyprlayer_core::models::{AgentControlLevel, HostStats};
use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::set_level;
use hyprlayer_e2e::desktop::{Shell, page, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::elevation;
use hyprlayer_ui::icon::{Assets, Key, Size, svg_data};
use hyprlayer_ui::popover;
use hyprlayer_ui::theme::tokens;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);

const GEAR: &str = "quick-settings";
const PANEL: &str = "quick-settings:panel";
const ROWS: [&str; 9] = [
    "quick-settings:appearance",
    "quick-settings:server-stats",
    "quick-settings:harness",
    "quick-settings:notify",
    "quick-settings:confirm-quit",
    "quick-settings:auto-update",
    "quick-settings:link:archived",
    "quick-settings:link:keyboard",
    "quick-settings:link:all-settings",
];

fn qs(d: &Value) -> &Value {
    &d["shell"]["quickSettings"]
}

fn open(d: &Value) -> bool {
    qs(d)["open"] == json!(true) && painted(d, PANEL)
}

fn closed(d: &Value) -> bool {
    qs(d)["open"] == json!(false) && !painted(d, PANEL)
}

fn link<'a>(d: &'a Value, to: &str) -> &'a Value {
    qs(d)["links"]
        .as_array()
        .and_then(|l| l.iter().find(|l| l["to"] == json!(to)))
        .unwrap_or(&Value::Null)
}

fn counted(d: &Value) -> bool {
    link(d, "workshop")["meta"]
        .as_str()
        .is_some_and(|m| m.contains(" agent") && m.contains(" skill"))
}

fn versioned(meta: &Value) -> bool {
    meta.as_str()
        .is_some_and(|m| m.starts_with(|c: char| c.is_ascii_digit()) && m.contains('.'))
}

/// The links as the golden pins them; Workshop's counts follow the CLI's bundle, and What's new
/// names the build's version, which every release cut moves, so only their shape.
fn links(d: &Value) -> Value {
    let rows = qs(d)["links"].as_array().cloned().unwrap_or_default();
    Value::Array(
        rows.into_iter()
            .map(|mut l| {
                if l["to"] == json!("workshop") {
                    l["meta"] = json!(if counted(d) {
                        "<agents> · <skills>"
                    } else {
                        "?"
                    });
                }
                if l["to"] == json!("whats-new") {
                    l["meta"] = json!(if versioned(&l["meta"]) {
                        "<version>"
                    } else {
                        "?"
                    });
                }
                l
            })
            .collect(),
    )
}

fn section(d: &Value) -> &str {
    d["shell"]["settings"]["section"]
        .as_str()
        .unwrap_or_default()
}

fn idle(d: &Value) -> bool {
    qs(d)["pending"] == json!(0)
}

async fn server_settings(j: &mut Journey, client: &RpcClient) -> AppSettings {
    let raw = j
        .call(client, Request::GetAppSettings {})
        .await
        .expect("get_app_settings");
    serde_json::from_value(raw).expect("decode the settings")
}

/// A directory where the server writes its temp file fails `set_app_settings` on every platform.
fn block_settings_writes(config: &Path, blocked: bool) {
    let tmp = config.join("settings.json.tmp");
    if blocked {
        std::fs::create_dir_all(&tmp).expect("block the settings write");
    } else {
        std::fs::remove_dir(&tmp).expect("unblock the settings write");
    }
}

/// The client state file's machine toggles, read from disk.
fn stored_toggles(file: &Path) -> Value {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .map(|v| v["toggles"].clone())
        .unwrap_or(Value::Null)
}

fn open_popover(shell: &mut Shell) -> (bool, Value) {
    shell.click(GEAR);
    shell.wait(PAINT, open)
}

fn synthetic_host_stats(cpu: f32, swap_gb: f64) -> HostStats {
    HostStats {
        load: Some([2.4, 2.0, 1.8]),
        cpus: 8,
        memory_used: 32.0e9,
        memory_total: 64.0e9,
        swap_used: swap_gb * 1.0e9,
        swap_total: 100.0e9,
        cpu_percent: Some(cpu),
        cpu_history: Some(vec![18.0, 24.0, 31.0, 42.0, 55.0, cpu]),
        memory_free: Some(16.0e9),
    }
}

fn push_host_stats(shell: &mut Shell, stats: HostStats) {
    shell.nav(|n, _, cx| {
        let query = n.services.host_stats.read(cx).query.clone();
        query.update(cx, |q, cx| q.set(stats, cx));
    });
    shell.cx.run_until_parked();
}

fn painted_status_tooltip(d: &Value) -> Option<String> {
    d["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|id| id.starts_with("tooltip:Connected"))
        .map(str::to_string)
}

#[test]
fn gpui_quick_settings() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let mut j = Journey::new("gpui_quick_settings", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let before = io.handle().block_on(server_settings(&mut j, &client));
    let mut shell = Shell::open(&io, &sandbox);

    j.step("the title bar's gear opens quick settings, every row painted");
    let (ready, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, GEAR)
    });
    shell.click(&format!("projects:{project}"));
    let ready = ready && shell.wait(PAINT, |d| page(d) == "board").0;
    let hovered = {
        let bounds = shell
            .cx
            .read(|cx| hyprlayer_ui::track::Tracker::find(cx, GEAR));
        if let Some(b) = bounds {
            let mut vcx = gpui::VisualTestContext::from_window(shell.window.into(), &shell.cx);
            vcx.simulate_mouse_move(b.center(), None, gpui::Modifiers::default());
            shell
                .cx
                .executor()
                .advance_clock(Duration::from_millis(700));
            vcx.run_until_parked();
        }
        painted(&shell.dump(), "quick-settings:tooltip")
    };
    let (shown, d) = open_popover(&mut shell);
    let menu_keeps_open = shell.action("hyprlayer::OpenSettings") && open(&shell.dump());
    shell.key("escape");
    let _ = shell.wait(PAINT, closed);
    let menu_opens = shell.action("hyprlayer::OpenSettings") && shell.wait(PAINT, open).0;
    let sidebar_before = shell.dump()["shell"]["sidebarCollapsed"].as_bool();
    let (_, sidebar_chord) = shell.chord("view.toggleProjectSidebar");
    let sidebar_flipped = shell
        .wait(PAINT, |d| {
            d["shell"]["sidebarCollapsed"].as_bool() != sidebar_before
        })
        .0;
    if sidebar_flipped {
        shell.chord("view.toggleProjectSidebar");
    }
    let (loaded, d) = if shown {
        shell.wait(SETTLE, |d| !qs(d)["server"].is_null() && counted(d))
    } else {
        (false, d)
    };
    let missing: Vec<&str> = ROWS.iter().copied().filter(|id| !painted(&d, id)).collect();
    j.guard(
        "it opens on a click with the gear marked open",
        ready && hovered && shown && menu_opens && menu_keeps_open && sidebar_chord && sidebar_flipped && qs(&d)["expanded"] == json!(true),
        json!({ "open": qs(&d)["open"], "expanded": qs(&d)["expanded"], "chord": qs(&d)["chord"].is_string(), "tooltip": hovered, "menuOpens": menu_opens, "menuKeepsOpen": menu_keeps_open, "sidebarWhilePopoverFocused": sidebar_flipped }),
    );
    j.guard(
        "every row paints with the state a fresh profile has",
        loaded
            && missing.is_empty()
            && qs(&d)["appearance"] == json!("volt")
            && qs(&d)["serverStats"] == json!(false)
            && qs(&d)["autoUpdate"] == json!(true)
            && qs(&d)["server"]["defaultHarness"] == json!("claude")
            && qs(&d)["error"].is_null(),
        json!({
            "missing": missing,
            "appearance": qs(&d)["appearance"],
            "serverStats": qs(&d)["serverStats"],
            "autoUpdate": qs(&d)["autoUpdate"],
            "server": qs(&d)["server"],
            "links": links(&d),
        }),
    );

    j.step("a menu opened before its button's tooltip shows stays clear of it");
    shell.key("escape");
    let _ = shell.wait(PAINT, closed);
    let over = [(GEAR, "quickSettings"), ("account", "account")].map(|(button, menu)| {
        let away = gpui::point(gpui::px(600.0), gpui::px(300.0));
        let tips = |d: &Value| {
            (d["painted"].as_array().into_iter().flatten())
                .filter(|id| id.as_str().is_some_and(|id| id.contains("tooltip")))
                .count()
        };
        shell.move_to(away);
        shell.advance_clock(Duration::from_secs(1));
        let hovered = shell.hover(button);
        shell.advance_clock(Duration::from_millis(700));
        let alone = tips(&shell.dump());
        shell.move_to(away);
        shell.advance_clock(Duration::from_secs(1));
        let again = shell.hover(button);
        shell.advance_clock(Duration::from_millis(150));
        let clicked = shell.click(button);
        shell.next_frames(3);
        shell.advance_clock(Duration::from_secs(1));
        let d = shell.dump();
        let opened = clicked && d["shell"][menu]["open"] == json!(true);
        shell.key("escape");
        shell.next_frames(1);
        json!({ "onHover": hovered && again && alone == 1, "opened": opened, "over": tips(&d) })
    });
    j.guard(
        "Settings and the account button each show a tooltip on a hover, and none over their open menu",
        (over.iter()).all(|o| *o == json!({ "onHover": true, "opened": true, "over": 0 })),
        json!({ "settings": over[0], "account": over[1] }),
    );
    let _ = open_popover(&mut shell);

    j.step("Escape, the chord and an outside press each close it");
    let escaped = shell.key("escape");
    let (gone, _) = shell.wait(PAINT, closed);
    let (_, chorded) = shell.chord("nav.settings");
    let (reopened, _) = shell.wait(PAINT, open);
    let (_, toggled) = shell.chord("nav.settings");
    let (shut, _) = shell.wait(PAINT, closed);
    j.guard(
        "Escape closes it, and the settings chord opens then closes it",
        escaped && gone && chorded && reopened && toggled && shut,
        json!({ "escape": escaped && gone, "chordOpens": reopened, "chordCloses": shut }),
    );
    let (again, _) = open_popover(&mut shell);
    // The status bar's server item sits under the backdrop, which takes the press.
    let reached = shell.click("status");
    let (outside, d) = shell.wait(PAINT, closed);
    j.guard(
        "a press outside closes it without reaching what is under it",
        again && outside && !reached && !painted(&d, "status-popover"),
        json!({ "statusPopover": painted(&d, "status-popover") }),
    );

    j.step("Appearance switches the theme");
    open_popover(&mut shell);
    let initial_unpicked = shell.dump()["theme"]["explicit"] == json!(false)
        && shell.dump()["theme"]["choice"] == json!("volt");
    shell.key("tab");
    shell.key("enter");
    let _ = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
    });
    shell.key("enter");
    let (same_enter_closed, d_same_enter) =
        shell.wait(PAINT, |d| qs(d)["menu"].is_null() && open(d));
    let same_enter_keeps_unpicked =
        same_enter_closed && d_same_enter["theme"]["explicit"] == json!(false);
    shell.key("space");
    let _ = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
    });
    shell.key("space");
    let (same_space_closed, d_same_space) =
        shell.wait(PAINT, |d| qs(d)["menu"].is_null() && open(d));
    let same_space_keeps_unpicked =
        same_space_closed && d_same_space["theme"]["explicit"] == json!(false);
    shell.click("quick-settings:appearance");
    let _ = shell.wait(PAINT, |d| painted(d, "quick-settings:appearance:volt"));
    shell.click("quick-settings:appearance:volt");
    let (same_click_closed, d_same_click) =
        shell.wait(PAINT, |d| qs(d)["menu"].is_null() && open(d));
    let same_click_keeps_unpicked =
        same_click_closed && d_same_click["theme"]["explicit"] == json!(false);
    j.guard(
        "picking the already-current theme leaves an unpicked user on the default without marking it chosen",
        initial_unpicked
            && same_enter_keeps_unpicked
            && same_space_keeps_unpicked
            && same_click_keeps_unpicked,
        json!({
            "initialUnpicked": initial_unpicked,
            "sameEnterKeepsUnpicked": same_enter_keeps_unpicked,
            "sameSpaceKeepsUnpicked": same_space_keeps_unpicked,
            "sameClickKeepsUnpicked": same_click_keeps_unpicked,
        }),
    );
    let mut themes = Vec::new();
    for (choice, mode) in [
        ("light", "light"),
        ("dark", "dark"),
        ("system", ""),
        ("volt", ""),
    ] {
        shell.click("quick-settings:appearance");
        let option = format!("quick-settings:appearance:{choice}");
        let (listed, _) = shell.wait(PAINT, |d| painted(d, &option));
        shell.click(&option);
        let (applied, d) = shell.wait(PAINT, |d| {
            d["theme"]["choice"] == json!(choice)
                && (mode.is_empty() || d["theme"]["mode"] == json!(mode))
        });
        let volt_tone_shown = painted(&d, "quick-settings:volt-tone-row");
        themes.push(json!({
            "choice": choice,
            "listed": listed,
            "applied": applied,
            "explicit": d["theme"]["explicit"],
            "selected": qs(&d)["appearance"],
            "voltToneShown": volt_tone_shown,
            "stillOpen": open(&d),
        }));
    }
    shell.click("quick-settings:volt-tone:dark");
    let (pinned_dark, d_dark) = shell.wait(PAINT, |d| {
        d["theme"]["voltTone"] == json!("dark") && d["theme"]["mode"] == json!("dark")
    });
    shell.click("quick-settings:volt-tone:light");
    let (pinned_light, d_light) = shell.wait(PAINT, |d| {
        d["theme"]["voltTone"] == json!("light") && d["theme"]["mode"] == json!("light")
    });
    shell.click("quick-settings:appearance");
    shell.wait(PAINT, |d| painted(d, "quick-settings:appearance:dark"));
    shell.click("quick-settings:appearance:dark");
    let (hidden_on_dark, _) = shell.wait(PAINT, |d| {
        d["theme"]["choice"] == json!("dark") && !painted(d, "quick-settings:volt-tone-row")
    });
    shell.click("quick-settings:appearance");
    shell.wait(PAINT, |d| painted(d, "quick-settings:appearance:volt"));
    shell.click("quick-settings:appearance:volt");
    let (kept_light, d_back) = shell.wait(PAINT, |d| {
        d["theme"]["choice"] == json!("volt")
            && d["theme"]["voltTone"] == json!("light")
            && d["theme"]["mode"] == json!("light")
            && painted(d, "quick-settings:volt-tone-row")
    });
    shell.click("quick-settings:volt-tone:auto");
    let (back_auto, _) = shell.wait(PAINT, |d| d["theme"]["voltTone"] == json!("auto"));
    j.guard(
        "Light, Dark+, System and Volt each apply from the theme picker, and Volt's Auto/Light/Dark control shows only for Volt and survives switching away and back",
        themes.iter().all(|t| {
            t["listed"] == json!(true)
                && t["applied"] == json!(true)
                && t["explicit"] == json!(true)
                && t["selected"] == t["choice"]
                && t["voltToneShown"] == json!(t["choice"] == json!("volt"))
                && t["stillOpen"] == json!(true)
        }) && pinned_dark
            && d_dark["theme"]["explicit"] == json!(true)
            && pinned_light
            && d_light["theme"]["explicit"] == json!(true)
            && hidden_on_dark
            && kept_light
            && qs(&d_back)["voltTone"] == json!("light")
            && back_auto,
        json!({
            "themes": themes,
            "pinnedDark": pinned_dark,
            "pinnedLight": pinned_light,
            "hiddenOnDark": hidden_on_dark,
            "keptLight": kept_light,
            "backAuto": back_auto,
        }),
    );

    j.step("Theme dropdown works from the keyboard");
    shell.key("escape");
    let _ = shell.wait(PAINT, closed);
    let _ = open_popover(&mut shell);
    shell.key("tab");
    shell.key("enter");
    let (opened_enter, _) = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
            && painted(d, "quick-settings:appearance:volt")
    });
    shell.key("down");
    shell.key("down");
    shell.key("up");
    shell.key("enter");
    let (picked_arrows, d_arrows) = shell.wait(PAINT, |d| {
        d["theme"]["choice"] == json!("system") && qs(d)["menu"].is_null() && open(d)
    });
    shell.key("space");
    let (opened_space, _) = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
    });
    shell.key("down");
    shell.key("space");
    let (picked_space, d_current) = shell.wait(PAINT, |d| {
        d["theme"]["choice"] == json!("light") && qs(d)["menu"].is_null() && open(d)
    });
    shell.key_held("enter");
    let held_enter_closed_ignored = qs(&shell.dump())["menu"].is_null() && open(&shell.dump());
    shell.key_held("space");
    let held_closed_ignored =
        held_enter_closed_ignored && qs(&shell.dump())["menu"].is_null() && open(&shell.dump());
    shell.key("down");
    let (opened_down, _) = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
    });
    shell.key_held("enter");
    let held_enter_open_ignored =
        qs(&shell.dump())["menu"] == json!("quick-settings:appearance") && open(&shell.dump());
    shell.key_held("space");
    let held_open_ignored = held_enter_open_ignored
        && qs(&shell.dump())["menu"] == json!("quick-settings:appearance")
        && open(&shell.dump());
    shell.key("end");
    shell.key("enter");
    let (picked_end, d_end) = shell.wait(PAINT, |d| {
        d["theme"]["choice"] == json!("matrix") && qs(d)["menu"].is_null() && open(d)
    });
    shell.key("enter");
    let _ = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
    });
    shell.key("home");
    shell.key("enter");
    let (picked_home, d_home) = shell.wait(PAINT, |d| {
        d["theme"]["choice"] == json!("volt") && qs(d)["menu"].is_null() && open(d)
    });
    shell.key("down");
    let _ = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
    });
    shell.key("escape");
    let (escaped_menu, _) = shell.wait(PAINT, |d| qs(d)["menu"].is_null() && open(d));
    shell.key("enter");
    let (refocused_after_escape, _) = shell.wait(PAINT, |d| {
        qs(d)["menu"] == json!("quick-settings:appearance")
    });
    shell.key("tab");
    let (tab_closed, _) = shell.wait(PAINT, |d| qs(d)["menu"].is_null() && open(d));
    shell.key("down");
    let moved_past_trigger = qs(&shell.dump())["menu"].is_null() && open(&shell.dump());
    j.guard(
        "Tab reaches the Theme dropdown; Enter, Space and Down open it on the current choice; Down/Up/End/Home move; Enter and Space pick; held Enter/Space repeats are ignored; Escape closes back to the trigger; Tab closes and moves on",
        opened_enter
            && picked_arrows
            && d_arrows["theme"]["choice"] == json!("system")
            && opened_space
            && picked_space
            && d_current["theme"]["choice"] == json!("light")
            && held_closed_ignored
            && opened_down
            && held_open_ignored
            && picked_end
            && d_end["theme"]["choice"] == json!("matrix")
            && picked_home
            && d_home["theme"]["choice"] == json!("volt")
            && escaped_menu
            && refocused_after_escape
            && tab_closed
            && moved_past_trigger,
        json!({
            "openedEnter": opened_enter,
            "pickedArrows": picked_arrows,
            "openedSpace": opened_space,
            "pickedSpace": picked_space,
            "heldClosedIgnored": held_closed_ignored,
            "openedDown": opened_down,
            "heldOpenIgnored": held_open_ignored,
            "pickedEnd": picked_end,
            "pickedHome": picked_home,
            "escapedMenu": escaped_menu,
            "refocusedAfterEscape": refocused_after_escape,
            "tabClosed": tab_closed,
            "movedPastTrigger": moved_past_trigger,
        }),
    );

    j.step("the machine's toggles survive a relaunch");
    let before_stats = shell.dump();
    let off_silent = !painted(&before_stats, "status-stats")
        && before_stats["shell"]["serverStats"]["polling"] == json!(false)
        && before_stats["shell"]["serverStats"]["fetches"] == json!(0);
    shell.click("quick-settings:server-stats");
    shell.click("quick-settings:auto-update");
    let (flipped, _) = shell.wait(PAINT, |d| {
        qs(d)["serverStats"] == json!(true) && qs(d)["autoUpdate"] == json!(false)
    });
    let file = sandbox.root.join("desktop/config/native-client-state.json");
    let (saved, on_disk) = shell.wait(PAINT, |_| {
        stored_toggles(&file) == json!({ "server_stats": true, "server_auto_update": false })
    });
    let on_disk = if saved {
        stored_toggles(&file)
    } else {
        on_disk
    };
    let mut shell = shell.reopen(&io, &sandbox);
    shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, GEAR)
    });
    let (_, d) = open_popover(&mut shell);
    j.guard(
        "server stats on and server updates off, on disk and after a relaunch",
        flipped
            && saved
            && qs(&d)["serverStats"] == json!(true)
            && qs(&d)["autoUpdate"] == json!(false),
        json!({
            "onDisk": saved.then_some(on_disk),
            "serverStats": qs(&d)["serverStats"],
            "autoUpdate": qs(&d)["autoUpdate"],
        }),
    );

    j.step("server stats drive the status bar, Server menu, swap hysteresis and visibility pause");
    shell.key("escape");
    let _ = shell.wait(PAINT, closed);
    let (live_stats, d_live) = shell.wait(SETTLE, |d| {
        painted(d, "status-stats")
            && painted(d, "stats-cpu")
            && painted(d, "stats-memory")
            && painted(d, "stats-agents")
            && painted(d, "stats-workstreams")
    });
    let live_info = &d_live["shell"]["serverStats"];
    let tooltip_has_percents = live_info["tooltip"]
        .as_str()
        .is_some_and(|t| t.contains("CPU ") && t.contains("Memory "));
    let live_polling =
        live_info["polling"] == json!(true) && live_info["fetches"].as_u64().is_some_and(|n| n > 0);
    shell.click("status");
    let (menu_open, _) = shell.wait(SETTLE, |d| {
        painted(d, "server-menu-stats")
            && painted(d, "server-host:cpu")
            && painted(d, "server-host:memory")
            && painted(d, "server-host:swap")
    });
    let menu_widened = shell
        .bounds_of("status-popover")
        .is_some_and(|b| (f32::from(b.size.width) - 360.0).abs() <= 2.0);
    shell.key("escape");
    let _ = shell.wait(PAINT, |d| !painted(d, "status-popover"));
    j.guard(
        "off stays silent, on paints status bar graphs, puts percents in the tooltip and widens the Server menu to 360px",
        off_silent && live_stats && live_polling && tooltip_has_percents && menu_open && menu_widened,
        json!({
            "offSilent": off_silent,
            "liveStats": live_stats,
            "polling": live_polling,
            "tooltipHasPercents": tooltip_has_percents,
            "menuOpen": menu_open,
            "menuWidened": menu_widened,
        }),
    );

    shell.set_visible(false);
    let d_hidden = shell.dump();
    let hidden_paused = d_hidden["shell"]["serverStats"]["polling"] == json!(false);
    let hidden_fetches_before = d_hidden["shell"]["serverStats"]["fetches"]
        .as_u64()
        .unwrap_or(0);
    shell.advance_clock(Duration::from_secs(9));
    let hidden_fetches_after = shell.dump()["shell"]["serverStats"]["fetches"]
        .as_u64()
        .unwrap_or(0);

    shell.nav(|n, _, cx| n.set_toggles(|t| t.server_stats = false, cx));
    let off_again = !painted(&shell.dump(), "status-stats");
    push_host_stats(&mut shell, synthetic_host_stats(25.0, 4.0));
    shell.nav(|n, _, cx| n.set_toggles(|t| t.server_stats = true, cx));
    let swap_below_ten = off_again && !painted(&shell.dump(), "stats-swap");
    push_host_stats(&mut shell, synthetic_host_stats(40.0, 12.0));
    let swap_at_twelve = painted(&shell.dump(), "stats-swap");
    push_host_stats(&mut shell, synthetic_host_stats(45.0, 7.0));
    let swap_held_at_seven = painted(&shell.dump(), "stats-swap");
    push_host_stats(&mut shell, synthetic_host_stats(35.0, 3.0));
    shell.advance_clock(Duration::from_secs(50));
    push_host_stats(&mut shell, synthetic_host_stats(35.0, 3.0));
    let swap_held_before_minute = painted(&shell.dump(), "stats-swap");
    shell.advance_clock(Duration::from_secs(15));
    push_host_stats(&mut shell, synthetic_host_stats(35.0, 3.0));
    let swap_hidden_after_minute = !painted(&shell.dump(), "stats-swap");
    push_host_stats(&mut shell, synthetic_host_stats(65.0, 14.0));
    let swap_returns = painted(&shell.dump(), "stats-swap");

    shell.click(&format!("projects:{project}"));
    let _ = shell.wait(PAINT, |d| page(d) == "board");
    let before_sync = shell.bounds_of("status-sync");
    let (sb_before, bd_before, sv_before) = shell.nav(|n, _, cx| {
        (
            n.sidebar.read(cx).renders(),
            n.board.read(cx).renders(),
            n.server_status.read(cx).renders(),
        )
    });
    push_host_stats(&mut shell, synthetic_host_stats(78.0, 16.0));
    let (sb_after, bd_after, sv_after) = shell.nav(|n, _, cx| {
        (
            n.sidebar.read(cx).renders(),
            n.board.read(cx).renders(),
            n.server_status.read(cx).renders(),
        )
    });
    let after_sync = shell.bounds_of("status-sync");
    let no_shift = before_sync.zip(after_sync).is_some_and(|(a, b)| {
        (f32::from(a.left()) - f32::from(b.left())).abs() <= 0.01
            && (f32::from(a.size.width) - f32::from(b.size.width)).abs() <= 0.01
    });
    let isolated_redraw = sb_after == sb_before && bd_after == bd_before && sv_after > sv_before;

    push_host_stats(&mut shell, synthetic_host_stats(25.0, 4.0));
    let hovered_status = shell.hover("status");
    shell.advance_clock(Duration::from_millis(700));
    let tip_before_id = painted_status_tooltip(&shell.dump());
    let tip_before_bounds = tip_before_id.as_deref().and_then(|id| shell.bounds_of(id));
    push_host_stats(&mut shell, synthetic_host_stats(82.0, 4.0));
    shell.next_frames(2);
    let tip_after_id = painted_status_tooltip(&shell.dump());
    let tip_after_bounds = tip_after_id.as_deref().and_then(|id| shell.bounds_of(id));
    let tooltip_updated_live = hovered_status
        && tip_before_id
            .as_deref()
            .is_some_and(|t| t.contains("CPU 25%"))
        && tip_after_id
            .as_deref()
            .is_some_and(|t| t.contains("CPU 82%"));
    let tooltip_stationary = tip_before_bounds
        .zip(tip_after_bounds)
        .is_some_and(|(a, b)| {
            (f32::from(a.origin.x) - f32::from(b.origin.x)).abs() <= 0.5
                && (f32::from(a.origin.y) - f32::from(b.origin.y)).abs() <= 0.5
                && (f32::from(a.size.width) - f32::from(b.size.width)).abs() <= 0.5
                && (f32::from(a.size.height) - f32::from(b.size.height)).abs() <= 0.5
        });
    shell.move_to(gpui::point(gpui::px(600.0), gpui::px(300.0)));
    shell.advance_clock(Duration::from_secs(1));

    shell.set_visible(true);
    let resumed_polling = shell.dump()["shell"]["serverStats"]["polling"] == json!(true);
    j.guard(
        "hiding the window pauses polling, swap holds until under 5% for a full minute, the open tooltip updates live without moving, and a sample updates the status bar without shifting or redrawing the sidebar or board",
        hidden_paused
            && hidden_fetches_after == hidden_fetches_before
            && resumed_polling
            && swap_below_ten
            && swap_at_twelve
            && swap_held_at_seven
            && swap_held_before_minute
            && swap_hidden_after_minute
            && swap_returns
            && no_shift
            && isolated_redraw
            && tooltip_updated_live
            && tooltip_stationary,
        json!({
            "hiddenPaused": hidden_paused,
            "hiddenFetchesDelta": hidden_fetches_after - hidden_fetches_before,
            "resumedPolling": resumed_polling,
            "swapBelowTen": swap_below_ten,
            "swapAtTwelve": swap_at_twelve,
            "swapHeldAtSeven": swap_held_at_seven,
            "swapHeldBeforeMinute": swap_held_before_minute,
            "swapHiddenAfterMinute": swap_hidden_after_minute,
            "swapReturns": swap_returns,
            "noShift": no_shift,
            "isolatedRedraw": isolated_redraw,
            "tooltipUpdatedLive": tooltip_updated_live,
            "tooltipStationary": tooltip_stationary,
        }),
    );
    let _ = open_popover(&mut shell);

    j.step("the server-backed rows land on the server");
    shell.wait(SETTLE, |d| !qs(d)["server"].is_null());
    shell.click("quick-settings:notify");
    shell.wait(SETTLE, idle);
    shell.click("quick-settings:confirm-quit");
    shell.wait(SETTLE, idle);
    shell.click("quick-settings:harness");
    let (listed, _) = shell.wait(PAINT, |d| painted(d, "quick-settings:harness:codex"));
    shell.click("quick-settings:harness:codex");
    let (settled, d) = shell.wait(SETTLE, |d| {
        idle(d) && qs(d)["server"]["defaultHarness"] == json!("codex")
    });
    let read = io.handle().block_on(server_settings(&mut j, &client));
    j.guard(
        "an independent client reads notify off, confirm-quit off and Codex as the default",
        listed
            && settled
            && open(&d)
            && read.notifications.enabled != before.notifications.enabled
            && read.quit.confirm != before.quit.confirm
            && read.providers.default_harness.as_deref() == Some("codex"),
        json!({
            "notify": read.notifications.enabled,
            "confirmQuit": read.quit.confirm,
            "defaultHarness": read.providers.default_harness,
            "shown": qs(&d)["server"],
        }),
    );

    j.step("a failed save shows its note until dismissed");
    block_settings_writes(&sandbox.app_config, true);
    shell.click("quick-settings:confirm-quit");
    let (failed, d) = shell.wait(SETTLE, |d| {
        idle(d) && qs(d)["error"].is_string() && painted(d, "quick-settings:error")
    });
    block_settings_writes(&sandbox.app_config, false);
    let read = io.handle().block_on(server_settings(&mut j, &client));
    j.guard(
        "the note shows and the row keeps the stored value",
        failed && qs(&d)["server"]["confirmQuit"] == json!(read.quit.confirm) && !read.quit.confirm,
        json!({ "error": qs(&d)["error"].is_string(), "confirmQuit": qs(&d)["server"]["confirmQuit"] }),
    );
    shell.click("quick-settings:error:dismiss");
    let (dismissed, d) = shell.wait(PAINT, |d| {
        qs(d)["error"].is_null() && !painted(d, "quick-settings:error")
    });
    let shared = shell.nav(|n, _, cx| n.services.settings.read(cx).error.is_some());
    j.guard(
        "Dismiss clears its own note and the popover stays open; the error other settings pages show stays",
        dismissed && open(&d) && shared,
        json!({ "error": qs(&d)["error"], "storeKeepsError": shared }),
    );

    j.step("another client's write reaches the open popover");
    // The config poll's reload of onboarding's write re-reads the store too; let it land first.
    std::thread::sleep(Duration::from_secs(3));
    shell.dump();
    io.handle()
        .block_on(j.call(&client, Request::SetQuitConfirm { confirm: true }))
        .expect("set_quit_confirm");
    let (followed, d) = shell.wait(SETTLE, |d| qs(d)["server"]["confirmQuit"] == json!(true));
    j.guard(
        "the row reads the new value with no re-read of its own",
        followed && open(&d),
        json!({ "confirmQuit": qs(&d)["server"]["confirmQuit"] }),
    );

    j.step("links navigate and close the popover");
    shell.click("quick-settings:link:keyboard");
    let (keyboard, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && section(d) == "keyboard" && closed(d)
    });
    let keyboard_at = json!({ "page": page(&d), "section": section(&d) });
    open_popover(&mut shell);
    shell.click("quick-settings:link:servers");
    let (servers, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && section(d) == "servers" && closed(d)
    });
    let servers_at = json!({ "page": page(&d), "section": section(&d) });
    open_popover(&mut shell);
    shell.click("quick-settings:link:all-settings");
    let (all, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && section(d) == "general" && closed(d)
    });
    let all_at = json!({ "page": page(&d), "section": section(&d) });
    open_popover(&mut shell);
    shell.click("quick-settings:link:archived");
    let (archive, d) = shell.wait(SETTLE, |d| painted(d, "archive") && closed(d));
    j.guard(
        "Keyboard shortcuts, Servers, All settings and Archived worktrees each open their page and close it",
        keyboard && servers && all && archive && qs(&d)["expanded"] == json!(true),
        json!({
            "keyboard": keyboard_at,
            "servers": servers_at,
            "all": all_at,
            "archive": painted(&d, "archive"),
            "gearOpen": qs(&d)["expanded"],
        }),
    );
    j.step("icons, muted text, input placeholders and shadows match design tokens");
    let (
        asset_stroke_15,
        icon_xs_18,
        icon_md_15,
        vendored_xs_18,
        vendored_md_15,
        muted_full,
        card_blur,
        pop_blur,
        popover_blur,
    ) = shell.cx.read(|cx| {
        let asset = Assets
            .load(&IconName::Close.path())
            .ok()
            .flatten()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let xs = String::from_utf8_lossy(svg_data(Key::Close, Size::Xs)).into_owned();
        let md = String::from_utf8_lossy(svg_data(Key::Close, Size::Md)).into_owned();
        let vxs = String::from_utf8_lossy(svg_data(Key::Projects, Size::Xs)).into_owned();
        let vmd = String::from_utf8_lossy(svg_data(Key::Projects, Size::Md)).into_owned();
        let t = tokens(cx);
        (
            asset.contains("stroke-width=\"1.5\"") && !asset.contains("stroke-width=\"2\""),
            xs.contains("stroke-width=\"1.8\""),
            md.contains("stroke-width=\"1.5\""),
            vxs.contains("stroke-width=\"1.8\""),
            vmd.contains("stroke-width=\"1.5\""),
            Theme::global(cx).colors.muted_foreground == t.ink_dim
                && t.ink_dim != t.ink_dim.opacity(0.7),
            elevation::card(cx)
                .first()
                .map(|s| f32::from(s.blur_radius)),
            elevation::pop(cx).first().map(|s| f32::from(s.blur_radius)),
            popover::pop_shadow(true)
                .first()
                .map(|s| f32::from(s.blur_radius)),
        )
    });
    j.guard(
        "icon strokes follow Icon.tsx widths, muted_foreground stays full ink_dim after Input renders, and shadow blur uses half CSS px",
        asset_stroke_15
            && icon_xs_18
            && icon_md_15
            && vendored_xs_18
            && vendored_md_15
            && muted_full
            && card_blur == Some(1.5)
            && pop_blur == Some(10.0)
            && popover_blur == Some(10.0),
        json!({
            "assetStroke15": asset_stroke_15,
            "iconXs18": icon_xs_18,
            "iconMd15": icon_md_15,
            "vendoredXs18": vendored_xs_18,
            "vendoredMd15": vendored_md_15,
            "mutedFull": muted_full,
            "cardBlur": card_blur,
            "popBlur": pop_blur,
            "popoverBlur": popover_blur,
        }),
    );

    shell.key("escape");
    shell.wait(PAINT, |d| !painted(d, "archive"));

    j.step("Take the tour opens the tour picker, and What's new opens the release notes");
    open_popover(&mut shell);
    shell.click("quick-settings:link:tour");
    let (picker_open, _) = shell.wait(PAINT, |d| {
        qs(d)["toursOpen"] == json!(true)
            && painted(d, "quick-settings:tour:lead-engineer")
            && painted(d, "quick-settings:tour:merge-queue")
    });
    shell.click("quick-settings:tour:lead-engineer");
    let (toured, d_tour) = shell.wait(SETTLE, |d| {
        d["tour"]["active"]["step"] == json!("fr.intro") && painted(d, "tour-coach") && closed(d)
    });
    let tour_at = d_tour["tour"]["active"]["step"].clone();
    shell.click("tour-skip-tour");
    shell.wait(PAINT, |d| d["tour"]["active"].is_null());
    open_popover(&mut shell);
    shell.click("quick-settings:link:whats-new");
    let (noted, d) = shell.wait(SETTLE, |d| painted(d, "release-notes") && closed(d));
    j.guard(
        "Take the tour opens the picker for Lead Engineer and Merge queue, and What's new opens this release's notes",
        picker_open && toured && noted,
        json!({ "tour": tour_at, "releaseNotes": painted(&d, "release-notes") }),
    );
    shell.click("release-notes-dismiss");
    shell.wait(PAINT, |d| !painted(d, "release-notes"));

    j.step("a drawer opened over the popover takes Escape first");
    shell.click(&format!("projects:{project}"));
    let on_project = shell.wait(PAINT, |d| page(d) == "board").0;
    let was = shell.bounds().size;
    shell.resize(600.0, 900.0);
    let (compact, _) = shell.wait(PAINT, |d| d["shell"]["compact"] == json!(true));
    let (held, _) = open_popover(&mut shell);
    let (_, chorded) = shell.chord("view.toggleProjectSidebar");
    let (drawered, mid) = shell.wait(PAINT, |d| {
        d["shell"]["drawer"] == json!("project") && open(d)
    });
    shell.key("escape");
    let (took, d) = shell.wait(PAINT, |d| d["shell"]["drawer"].is_null());
    j.guard(
        "the newer drawer closes and the popover stays, as the layer opened last wins",
        on_project && compact && held && drawered && took && open(&d),
        json!({
            "project": on_project, "compact": compact, "popoverOpened": held, "chord": chorded,
            "afterChord": { "drawer": mid["shell"]["drawer"], "popover": qs(&mid)["open"] },
            "drawerOverIt": drawered,
            "drawer": d["shell"]["drawer"], "popover": qs(&d)["open"],
        }),
    );
    shell.key("escape");
    let (then, d) = shell.wait(PAINT, closed);
    j.guard(
        "the next Escape then closes the popover",
        then && d["shell"]["drawer"].is_null(),
        json!({ "popover": qs(&d)["open"], "drawer": d["shell"]["drawer"] }),
    );
    shell.resize(f32::from(was.width), f32::from(was.height));

    j.step("only a Lead workstream counts as 0 workstreams, and the Lead panel clears old host stats after a pause");
    io.handle()
        .block_on(set_level(&mut j, &client, AgentControlLevel::Full));
    let _ = io.handle().block_on(j.call(
        &client,
        Request::SetLeadHarness {
            project_path: project.clone(),
            harness: Some(Harness::Claude),
        },
    ));
    let _ = io.handle().block_on(j.call(
        &client,
        Request::MessageLead {
            project_path: project.clone(),
            text: "E2E_LEAD".into(),
        },
    ));
    let (lead_ws_ready, d_lead_ws) = shell.wait(Duration::from_secs(120), |d| {
        d["shell"]["lead"]["workstream"].is_string()
            && d["shell"]["serverStats"]["shown"] == json!(true)
    });
    let raw_ws_count = shell.nav(|n, _, cx| n.workstreams.read(cx).current(cx).map(Vec::len));
    let bar_ws_count = d_lead_ws["shell"]["serverStats"]["workstreams"].as_u64();
    let tip_ws_zero = d_lead_ws["shell"]["serverStats"]["tooltip"]
        .as_str()
        .is_some_and(|t| t.contains("0 workstreams"));
    let menu_ws_count = shell.nav(|n, _, cx| n.server_popover.read(cx).counts_in(n, cx).1);
    j.guard(
        "with only a Lead workstream, bar, tooltip and Server menu report 0 workstreams",
        lead_ws_ready
            && raw_ws_count == Some(1)
            && bar_ws_count == Some(0)
            && tip_ws_zero
            && menu_ws_count == Some(0),
        json!({
            "rawWorkstreams": raw_ws_count,
            "barWorkstreams": bar_ws_count,
            "tooltipZero": tip_ws_zero,
            "menuWorkstreams": menu_ws_count,
        }),
    );

    if shell.dump()["shell"]["lead"]["dock"] != json!("open") {
        shell.click("lead-dock-expand");
    }
    let (lead_and_bar_ready, _) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == json!("open")
            && !d["shell"]["lead"]["host"].is_null()
            && painted(d, "status-stats")
    });
    push_host_stats(&mut shell, synthetic_host_stats(40.0, 12.0));
    push_host_stats(&mut shell, synthetic_host_stats(45.0, 7.0));
    shell.next_frames(2);
    let d_before_hide = shell.dump();
    let bar_w_before = shell
        .bounds_of("status-sync")
        .map(|b| f32::from(b.size.width));
    let swap_before_hide = painted(&d_before_hide, "stats-swap");
    shell.link().stalled.store(true, Ordering::Relaxed);
    shell.set_visible(false);
    let paused_on_hide = shell.dump()["shell"]["serverStats"]["polling"] == json!(false);
    shell.set_visible(true);
    let d_first_on = shell.dump();
    let bar_w_after = shell
        .bounds_of("status-sync")
        .map(|b| f32::from(b.size.width));
    let bar_width_kept = bar_w_before
        .zip(bar_w_after)
        .is_some_and(|(a, b)| (a - b).abs() <= 0.5);
    let swap_kept_on_return = painted(&d_first_on, "stats-swap");
    let host_kept_switch_on = !d_first_on["shell"]["lead"]["host"].is_null();
    shell.link().stalled.store(false, Ordering::Relaxed);

    shell.nav(|n, _, cx| n.set_toggles(|t| t.server_stats = false, cx));
    let (lead_host_loaded, _) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == json!("open") && !d["shell"]["lead"]["host"].is_null()
    });
    shell.link().stalled.store(true, Ordering::Relaxed);
    shell.set_visible(false);
    shell.set_visible(true);
    let d_first_off = shell.dump();
    let host_kept_switch_off = !d_first_off["shell"]["lead"]["host"].is_null();
    shell.link().stalled.store(false, Ordering::Relaxed);

    shell.set_visible(false);
    let kept_while_hidden =
        shell.nav(|n, _, cx| n.services.host_stats.read(cx).current(cx).is_some());
    shell.click("lead-dock-minimize");
    let (lead_paused, _) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == json!("closed")
            && d["shell"]["serverStats"]["polling"] == json!(false)
    });
    let cleared_on_close_while_hidden =
        shell.nav(|n, _, cx| n.services.host_stats.read(cx).current(cx).is_none());
    shell.set_visible(true);
    shell.click("lead-dock-expand");
    let (lead_reloaded, _) = shell.wait(SETTLE, |d| {
        d["shell"]["lead"]["dock"] == json!("open") && !d["shell"]["lead"]["host"].is_null()
    });
    j.guard(
        "hiding and showing the window keeps the bar width, swap at 7%, and Lead host (switch on and off), while closing the last viewer while hidden clears",
        lead_and_bar_ready
            && swap_before_hide
            && paused_on_hide
            && bar_width_kept
            && swap_kept_on_return
            && host_kept_switch_on
            && lead_host_loaded
            && host_kept_switch_off
            && kept_while_hidden
            && lead_paused
            && cleared_on_close_while_hidden
            && lead_reloaded,
        json!({
            "pausedOnHide": paused_on_hide,
            "barWidthKept": bar_width_kept,
            "swapKeptOnReturn": swap_kept_on_return,
            "hostKeptSwitchOn": host_kept_switch_on,
            "hostKeptSwitchOff": host_kept_switch_off,
            "keptWhileHidden": kept_while_hidden,
            "clearedOnCloseWhileHidden": cleared_on_close_while_hidden,
            "reloaded": lead_reloaded,
        }),
    );
    shell.nav(|n, _, cx| n.set_toggles(|t| t.server_stats = true, cx));
    let _ = shell.wait(SETTLE, |d| painted(d, "status-stats"));

    j.step("a dropped server closes it and keeps it shut");
    let killed = io.handle().block_on(server.kill());
    let (lost, d) = shell.wait(SETTLE, |d| d["connection"]["state"] != json!("connected"));
    let closed_on_drop = closed(&d);
    let lead_host_cleared_on_drop = d["shell"]["lead"]["host"].is_null();
    shell.click(GEAR);
    let (_, chord) = shell.chord("nav.settings");
    let d = shell.dump();
    let stats_cleared_on_drop = !painted(&d, "status-stats") && !painted(&d, "stats-swap");
    j.guard(
        "the popover closes on the drop, stats and Lead host clear with no graphs or zeros, and neither the gear nor the chord opens it",
        killed
            && lost
            && closed_on_drop
            && closed(&d)
            && stats_cleared_on_drop
            && lead_host_cleared_on_drop
            && qs(&d)["expanded"] == json!(false),
        json!({
            "closedOnDrop": closed_on_drop,
            "afterClick": closed(&d),
            "statsClearedOnDrop": stats_cleared_on_drop,
            "leadHostClearedOnDrop": lead_host_cleared_on_drop,
            "chordHandled": chord,
        }),
    );

    shell.quit();
    j.finish();
}
