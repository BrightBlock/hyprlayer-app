//! Settings through the GPUI shell: all eight themes and zoom, which persist across a relaunch,
//! and server settings changed by clicks and read back over an independent client
//! (`settings_persistence`). The CLI's `config.json` is never written. Needs `--features gpui`.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::Entity;
use hyprlayer_core::Harness;
use hyprlayer_core::omarchy;
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Navigation;
use hyprlayer_desktop::settings_store::{self as store, Settings};
use hyprlayer_desktop::{omarchy as desktop_omarchy, terminal_theme};
use hyprlayer_e2e::desktop::{Shell, mac, page, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::theme::{Mode as UiMode, Tokens, mode as ui_mode, rgb_hex, tokens as ui_tokens};

const SETTLE: Duration = Duration::from_secs(30);

fn stage_omarchy_theme(dir: &Path, name: &str) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/omarchy")
        .join(name)
        .join("colors.toml");
    std::fs::create_dir_all(dir.join("theme")).expect("stage the Omarchy dir");
    std::fs::copy(&fixture, dir.join("theme").join("colors.toml")).expect("copy the palette");
    std::fs::write(dir.join("theme.name"), format!("{name}\n")).expect("name the theme");
}

/// `tokyo-night` from core's vendored Omarchy fixtures, as `~/.local/state/omarchy/current`.
fn stage_omarchy(sandbox: &Sandbox) -> std::path::PathBuf {
    let dir = sandbox.root.join("omarchy-current");
    stage_omarchy_theme(&dir, "tokyo-night");
    dir
}

fn token_palette(t: Tokens) -> Value {
    json!({
        "surface": rgb_hex(t.surface),
        "panel": rgb_hex(t.panel),
        "panel2": rgb_hex(t.panel_2),
        "edge": rgb_hex(t.edge),
        "edge2": rgb_hex(t.edge_2),
        "lineStrong": rgb_hex(t.line_strong),
        "ink": rgb_hex(t.ink),
        "ink2": rgb_hex(t.ink_2),
        "inkDim": rgb_hex(t.ink_dim),
        "ink4": rgb_hex(t.ink_4),
        "accent": rgb_hex(t.accent),
        "accentHover": rgb_hex(t.accent_hover),
        "accentInk": rgb_hex(t.accent_ink),
        "accentSoft": rgb_hex(t.accent_soft),
        "info": rgb_hex(t.info),
        "ok": rgb_hex(t.ok),
        "warn": rgb_hex(t.warn),
        "bad": rgb_hex(t.bad),
        "diffAdd": rgb_hex(t.diff_add),
        "diffDel": rgb_hex(t.diff_del),
        "brand": rgb_hex(t.brand),
        "brandSoft": rgb_hex(t.brand_soft),
    })
}

fn omarchy_colors_report(shell: &Shell, palette: &omarchy::OmarchyTheme) -> (bool, Value) {
    shell.cx.read(|cx| {
        let installed = ui_tokens(cx);
        let expected = desktop_omarchy::tokens(palette);
        let actual_tokens = token_palette(installed);
        let expected_tokens = token_palette(expected);
        let tokens_match = actual_tokens == expected_tokens;

        let colors = gpui_component::Theme::global(cx).colors;
        let component_match = [
            (colors.background, expected.surface),
            (colors.foreground, expected.ink),
            (colors.border, expected.edge),
            (colors.title_bar, expected.surface),
            (colors.title_bar_border, expected.edge),
            (colors.window_border, expected.edge),
            (colors.popover, expected.panel),
            (colors.popover_foreground, expected.ink),
            (colors.primary, expected.accent),
            (colors.primary_active, expected.accent_hover),
            (colors.primary_foreground, expected.accent_ink),
            (colors.primary_hover, expected.accent_hover),
            (colors.button_primary, expected.accent),
            (colors.button_primary_active, expected.accent_hover),
            (colors.button_primary_foreground, expected.accent_ink),
            (colors.button_primary_hover, expected.accent_hover),
            (colors.muted, expected.panel_2),
            (colors.muted_foreground, expected.ink_dim),
        ]
        .into_iter()
        .all(|(actual, exp)| rgb_hex(actual) == rgb_hex(exp));

        let actual_terminal = shell.desktop.read(cx).connection.read(cx).terminal_theme();
        let expected_terminal = desktop_omarchy::terminal(palette);
        let terminal_match = actual_terminal == expected_terminal;
        let mode_match = ui_mode(cx) == desktop_omarchy::mode(palette);

        (
            tokens_match && component_match && terminal_match && mode_match,
            json!({
                "tokensMatch": tokens_match,
                "componentMatch": component_match,
                "terminalMatch": terminal_match,
                "modeMatch": mode_match,
                "terminalDark": actual_terminal.dark,
                "tokens": actual_tokens,
            }),
        )
    })
}

fn os_fallback_report(shell: &Shell, mode_name: &str) -> (bool, Value) {
    let expected_mode = if mode_name == "dark" {
        UiMode::Dark
    } else {
        UiMode::Light
    };
    shell.cx.read(|cx| {
        let mode_match = ui_mode(cx) == expected_mode;
        let tokens_match =
            token_palette(ui_tokens(cx)) == token_palette(Tokens::for_mode(expected_mode));
        let terminal_match = shell.desktop.read(cx).connection.read(cx).terminal_theme()
            == terminal_theme::for_mode(expected_mode);
        (
            mode_match && tokens_match && terminal_match,
            json!({
                "modeMatch": mode_match,
                "tokensMatch": tokens_match,
                "terminalMatch": terminal_match,
            }),
        )
    })
}

fn select_all() -> &'static str {
    if mac() { "cmd-a" } else { "ctrl-a" }
}

fn theme(d: &Value) -> &Value {
    &d["theme"]
}

fn section(d: &Value) -> &str {
    d["shell"]["settings"]["section"]
        .as_str()
        .unwrap_or_default()
}

fn settings_page(d: &Value) -> &Value {
    &d["shell"]["settings"]["page"]
}

fn cli_config(sandbox: &Sandbox) -> Option<String> {
    std::fs::read_to_string(sandbox.cli_config()).ok()
}

async fn server_settings(j: &mut Journey, client: &RpcClient) -> AppSettings {
    let raw = j
        .call(client, Request::GetAppSettings {})
        .await
        .expect("get_app_settings");
    serde_json::from_value(raw).expect("decode the settings")
}

/// How a number field is driven: an arrow click, an Up/Down key, typing then Enter, or typing a
/// draft and clicking an arrow over it.
enum Act {
    Arrow(&'static str),
    Key(&'static str),
    Type(&'static str),
    Draft(&'static str, &'static str),
}

impl Act {
    fn run(&self, shell: &mut Shell, id: &str) -> bool {
        match self {
            Self::Arrow(way) => shell.click(&format!("{id}:{way}")),
            Self::Key(key) => {
                let focused = shell.click(id);
                shell.key(key);
                focused
            }
            Self::Type(text) => {
                let focused = replace_text(shell, id, text);
                shell.key("enter");
                focused
            }
            Self::Draft(text, way) => {
                replace_text(shell, id, text) && shell.click(&format!("{id}:{way}"))
            }
        }
    }
}

fn replace_text(shell: &mut Shell, id: &str, text: &str) -> bool {
    let focused = shell.click(id);
    shell.key(select_all());
    shell.type_text(text);
    focused
}

/// Runs each act until the field and the server both show its value; stops at the first that doesn't.
fn drive_number(
    io: &Io,
    j: &mut Journey,
    shell: &mut Shell,
    client: &RpcClient,
    (id, name): (&str, &str),
    stored: fn(&AppSettings) -> f64,
    acts: &[(Act, f64)],
) -> (bool, Vec<f64>) {
    let mut seen = Vec::new();
    for (act, want) in acts {
        let acted = act.run(shell, id);
        let text = json!(want.to_string());
        let (settled, _) = shell.wait(SETTLE, |d| {
            let field = &d["shell"]["settings"]["page"]["fields"][name];
            d["shell"]["settings"]["store"]["pending"] == json!(0)
                && field["text"] == text
                && field["saved"] == text
        });
        let read = stored(&io.handle().block_on(server_settings(j, client)));
        seen.push(read);
        if !(acted && settled && read == *want) {
            return (false, seen);
        }
    }
    (true, seen)
}

#[test]
fn gpui_settings() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_settings", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let settings_path = sandbox.app_config.join("settings.json");
    let mut seeded = sandbox.read_json(&settings_path);
    seeded["worktreeRoot"] = json!("~//wt");
    std::fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&seeded).expect("encode settings"),
    )
    .expect("seed a doubled-separator worktree location");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let omarchy_dir = stage_omarchy(&sandbox);
    let palette = omarchy::status(Some(&omarchy_dir))
        .theme
        .expect("the fixture resolves");
    let token = |name: &str| {
        palette
            .tokens
            .iter()
            .find(|t| t.name == name)
            .map(|t| t.value.to_lowercase())
    };
    let (omarchy_surface, omarchy_accent) = (token("--color-surface"), token("--color-accent"));
    let config_before = cli_config(&sandbox);
    let before = io.handle().block_on(server_settings(&mut j, &client));
    let mut shell = Shell::open_with(&io, &sandbox, "proxy", Some(omarchy_dir.clone()));

    j.step("a settings RPC sent before settings load still lands");
    let stub = sandbox
        .root
        .join("ollama-stub")
        .to_string_lossy()
        .into_owned();
    let unloaded = settings_store(&mut shell)
        .1
        .read_with(&shell.cx, |s, _| s.view().is_none());
    let early = override_ollama(&mut shell, Some(stub.clone()));
    let (landed, _) = shell.wait(SETTLE, |_| early.get().is_some());
    let stored = io.handle().block_on(client.get_app_settings()).ok();
    let drained = until(&mut shell, |shell| {
        settings_store_idle(&settings_store_of(shell), shell)
    });
    j.guard(
        "the queued override reaches the server, and the queue drains and loads",
        unloaded
            && landed
            && early.get() == Some(true)
            && stored
                .as_ref()
                .and_then(|s| s.binary_overrides.get(&BinaryKind::Ollama))
                == Some(&stub)
            && drained,
        json!({ "unloaded": unloaded, "landed": early.get(), "drained": drained }),
    );

    j.step("an Omarchy palette takes over the default System mode");
    let (ready, d) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    j.guard(
        "a user who never picked a theme follows Omarchy",
        ready
            && theme(&d)["choice"] == json!("omarchy")
            && theme(&d)["explicit"] == json!(false)
            && theme(&d)["resolved"] == json!("omarchy")
            && theme(&d)["surface"].as_str().map(str::to_lowercase) == omarchy_surface,
        json!({ "theme": theme(&d) }),
    );
    let (tokyo_ok, tokyo_evidence) = omarchy_colors_report(&shell, &palette);
    j.guard(
        "Omarchy paints every UI token, component color, and terminal ANSI palette for tokyo-night",
        tokyo_ok,
        tokyo_evidence,
    );

    j.step("live Omarchy palette reload switches UI and terminal colors including light mode");
    stage_omarchy_theme(&omarchy_dir, "flexoki-light");
    let flexoki_palette = omarchy::status(Some(&omarchy_dir))
        .theme
        .expect("flexoki-light fixture resolves");
    let (reloaded, d) = shell.wait(SETTLE, |d| {
        theme(d)["omarchy"] == json!("flexoki-light") && theme(d)["mode"] == json!("light")
    });
    let (flexoki_ok, flexoki_evidence) = omarchy_colors_report(&shell, &flexoki_palette);
    j.guard(
        "live reload applies flexoki-light in light mode across UI tokens, chrome, and terminal colors",
        reloaded
            && flexoki_ok
            && theme(&d)["choice"] == json!("omarchy")
            && theme(&d)["explicit"] == json!(false)
            && theme(&d)["resolved"] == json!("omarchy")
            && theme(&d)["surface"] == json!("#fffcf0")
            && theme(&d)["panel"] == json!("#f2efe4")
            && theme(&d)["ink"] == json!("#100f0f")
            && theme(&d)["accent"] == json!("#205ea6")
            && theme(&d)["titleBar"] == json!("#fffcf0"),
        json!({
            "theme": theme(&d),
            "colors": flexoki_evidence,
        }),
    );

    j.step(
        "removing Omarchy reverts an unpicked theme to OS colors, and restoring re-applies Omarchy",
    );
    std::fs::remove_file(omarchy_dir.join("theme.name")).expect("uninstall Omarchy theme");
    let (removed, d) = shell.wait(SETTLE, |d| {
        theme(d)["omarchy"].is_null() && theme(d)["choice"] == json!("system")
    });
    let unpicked_os = if theme(&d)["mode"] == json!("dark") {
        "dark"
    } else {
        "light"
    };
    let (os_ok, os_evidence) = os_fallback_report(&shell, unpicked_os);
    j.guard(
        "uninstalling Omarchy returns an unpicked choice to system and paints OS colors",
        removed
            && os_ok
            && theme(&d)["explicit"] == json!(false)
            && theme(&d)["resolved"] == json!(unpicked_os),
        json!({
            "choice": theme(&d)["choice"],
            "explicit": theme(&d)["explicit"],
            "fallback": os_evidence,
        }),
    );
    stage_omarchy_theme(&omarchy_dir, "tokyo-night");
    let (restored, d) = shell.wait(SETTLE, |d| {
        theme(d)["omarchy"] == json!("tokyo-night") && theme(d)["choice"] == json!("omarchy")
    });
    let (restored_ok, restored_evidence) = omarchy_colors_report(&shell, &palette);
    j.guard(
        "restoring Omarchy re-engages tokyo-night for an unpicked user",
        restored
            && restored_ok
            && theme(&d)["explicit"] == json!(false)
            && theme(&d)["resolved"] == json!("omarchy"),
        json!({
            "theme": theme(&d),
            "colors": restored_evidence,
        }),
    );

    j.step("the settings chord's All settings opens Settings on General");
    let handled = open_settings(&mut shell);
    let (open, d) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings-nav:appearance")
    });
    j.guard(
        "the page and its section nav paint",
        handled && open && section(&d) == "general",
        json!({ "route": d["shell"]["route"], "section": section(&d) }),
    );

    j.step("each of the eight themes applies from Appearance");
    shell.click("settings-nav:appearance");
    let (shown, d) = shell.wait(SETTLE, |d| painted(d, "settings:theme:matrix"));
    let offered: Vec<Value> = settings_page(&d)["themes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| t["id"].clone())
        .collect();
    j.guard(
        "all eight are offered, Omarchy included, in THEMES' order",
        shown
            && offered
                == [
                    "system",
                    "omarchy",
                    "light",
                    "claude",
                    "dark",
                    "solarized",
                    "cobalt",
                    "matrix",
                ]
                .map(|id| json!(id)),
        json!({ "offered": offered }),
    );
    // index.css's literals for the fixed palettes; Omarchy's come from core's resolver.
    let expected: [(&str, &str, Option<String>, Option<String>); 7] = [
        (
            "light",
            "light",
            Some("#f7f7f7".into()),
            Some("#111111".into()),
        ),
        (
            "claude",
            "claude",
            Some("#1f1e1d".into()),
            Some("#d97757".into()),
        ),
        (
            "dark",
            "dark",
            Some("#111113".into()),
            Some("#ececee".into()),
        ),
        (
            "solarized",
            "solarized",
            Some("#002b36".into()),
            Some("#cb4b16".into()),
        ),
        (
            "cobalt",
            "cobalt",
            Some("#193549".into()),
            Some("#66c4ff".into()),
        ),
        (
            "matrix",
            "matrix",
            Some("#050905".into()),
            Some("#3fb950".into()),
        ),
        (
            "omarchy",
            "omarchy",
            omarchy_surface.clone(),
            omarchy_accent.clone(),
        ),
    ];
    for (id, resolved, surface, accent) in expected {
        let clicked = shell.click(&format!("settings:theme:{id}"));
        let (applied, d) = shell.wait(SETTLE, |d| theme(d)["choice"] == json!(id));
        let t = theme(&d);
        j.guard(
            &format!("{id} paints its palette"),
            clicked
                && applied
                && t["explicit"] == json!(true)
                && t["resolved"] == json!(resolved)
                && t["surface"].as_str().map(str::to_lowercase) == surface
                && t["accent"].as_str().map(str::to_lowercase) == accent
                && t["titleBar"] == t["surface"],
            json!({ "theme": t }),
        );
    }
    shell.click("settings:theme:system");
    let (system, d) = shell.wait(SETTLE, |d| theme(d)["choice"] == json!("system"));
    let os = if theme(&d)["mode"] == json!("dark") {
        "dark"
    } else {
        "light"
    };
    j.guard(
        "System follows the OS appearance, and an explicit pick stops Omarchy taking over",
        system && theme(&d)["resolved"] == json!(os) && theme(&d)["explicit"] == json!(true),
        json!({ "resolved": theme(&d)["resolved"], "explicit": theme(&d)["explicit"] }),
    );
    shell.click("settings:theme:solarized");
    shell.wait(SETTLE, |d| theme(d)["choice"] == json!("solarized"));

    j.step("zoom scales the window at 1.2 per level");
    let row = |shell: &mut Shell| {
        shell
            .bounds_of("settings-nav:general")
            .map(|b| f32::from(b.size.height))
    };
    let base = row(&mut shell);
    let (_, zoom_in) = shell.chord("view.zoomIn");
    shell.chord("view.zoomIn");
    let (zoomed, d) = shell.wait(SETTLE, |d| d["zoom"]["level"] == json!(2));
    let grown = row(&mut shell);
    let ratio = base
        .zip(grown)
        .map(|(a, b)| (b / a * 100.0).round() / 100.0);
    j.guard(
        "two zoom-ins give level 2, a 23.04px rem and rows 1.44 times as tall",
        zoom_in && zoomed && d["zoom"]["remSize"] == json!(23.04f32) && ratio == Some(1.44),
        json!({ "zoom": d["zoom"], "ratio": ratio }),
    );
    shell.chord("view.zoomOut");
    let (out, _) = shell.wait(SETTLE, |d| d["zoom"]["level"] == json!(1));
    let clicked = shell.click("settings:zoom:inc");
    let (stepped, d) = shell.wait(SETTLE, |d| d["zoom"]["level"] == json!(2));
    j.guard(
        "zoom out steps one level, and the Appearance stepper steps the same zoom",
        out && clicked && stepped && settings_page(&d)["zoom"] == json!(2),
        json!({ "zoom": d["zoom"]["level"], "page": settings_page(&d)["zoom"] }),
    );
    let (_, reset) = shell.chord("view.zoomReset");
    let (back, d) = shell.wait(SETTLE, |d| d["zoom"]["level"] == json!(0));
    let restored = row(&mut shell);
    j.guard(
        "reset returns to 100%",
        reset && back && restored == base && d["zoom"]["remSize"] == json!(16.0f32),
        json!({ "zoom": d["zoom"] }),
    );
    shell.chord("view.zoomIn");
    shell.click("settings:text-size:large");
    shell.click("settings:terminal-font:inc");
    let (set, d) = shell.wait(SETTLE, |d| {
        d["zoom"]["level"] == json!(1)
            && d["zoom"]["textSize"] == json!("large")
            && d["zoom"]["terminalFontSize"] == json!(13)
    });
    j.guard(
        "text size and the terminal font size change from Appearance",
        set,
        json!({ "zoom": d["zoom"] }),
    );

    j.step("the look persists across a relaunch");
    let state = sandbox
        .root
        .join("desktop")
        .join("config")
        .join("native-client-state.json");
    let (saved, _) = shell.wait(SETTLE, |_| {
        std::fs::read_to_string(&state).is_ok_and(|raw| {
            serde_json::from_str::<Value>(&raw).is_ok_and(|v| {
                v["appearance"]["theme"] == json!("solarized")
                    && v["appearance"]["zoom"] == json!(1)
            })
        })
    });
    shell.quit();
    let mut shell = Shell::open_with(&io, &sandbox, "proxy-2", Some(omarchy_dir.clone()));
    let (relaunched, d) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    j.guard(
        "the relaunched shell opens Solarized at 120% with Large text, not Omarchy",
        saved
            && relaunched
            && theme(&d)["choice"] == json!("solarized")
            && theme(&d)["surface"] == json!("#002b36")
            && d["zoom"]["level"] == json!(1)
            && d["zoom"]["textSize"] == json!("large")
            && d["zoom"]["terminalFontSize"] == json!(13),
        json!({ "theme": theme(&d)["choice"], "zoom": d["zoom"] }),
    );

    server_settings_through_the_ui(&mut j, &io, &client, &mut shell, &before);

    j.step("a settings RPC between two patches lands in order");
    let base = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    let automerge = !base.git.automerge;
    let store_entity = settings_store_of(&shell);
    shell.cx.update(|cx| {
        store_entity.update(cx, |s, cx| s.save(move |a| a.git.automerge = automerge, cx))
    });
    let middle = override_ollama(&mut shell, None);
    shell.cx.update(|cx| {
        store_entity.update(cx, |s, cx| {
            s.save(|a| a.full_disk_access_notice_dismissed = true, cx)
        })
    });
    let settled = until(&mut shell, |shell| {
        middle.get().is_some() && settings_store_idle(&store_entity, shell)
    });
    let after = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("get_app_settings");
    j.guard(
        "both patches and the override reset are on the server; the reset didn't undo the first patch",
        settled
            && middle.get() == Some(true)
            && after.git.automerge == automerge
            && after.full_disk_access_notice_dismissed
            && !after.binary_overrides.contains_key(&BinaryKind::Ollama),
        json!({ "settled": settled, "landed": middle.get() }),
    );

    j.step("explicit Omarchy keeps its choice and falls back to OS colors when uninstalled");
    shell.click("settings-nav:appearance");
    let (appearance_open, _) = shell.wait(SETTLE, |d| painted(d, "settings:theme:omarchy"));
    let picked = shell.click("settings:theme:omarchy");
    let (omarchy_active, d) = shell.wait(SETTLE, |d| {
        theme(d)["choice"] == json!("omarchy")
            && theme(d)["explicit"] == json!(true)
            && theme(d)["resolved"] == json!("omarchy")
    });
    let (active_ok, _) = omarchy_colors_report(&shell, &palette);
    std::fs::remove_file(omarchy_dir.join("theme.name")).expect("remove Omarchy theme.name");
    let (dropped, d_drop) = shell.wait(SETTLE, |d| theme(d)["omarchy"].is_null());
    let drop_os = if theme(&d_drop)["mode"] == json!("dark") {
        "dark"
    } else {
        "light"
    };
    let (drop_ok, drop_evidence) = os_fallback_report(&shell, drop_os);
    j.guard(
        "an explicit Omarchy selection retains its choice and renders OS colors after uninstall",
        appearance_open
            && picked
            && omarchy_active
            && active_ok
            && dropped
            && drop_ok
            && theme(&d)["resolved"] == json!("omarchy")
            && theme(&d_drop)["choice"] == json!("omarchy")
            && theme(&d_drop)["explicit"] == json!(true)
            && theme(&d_drop)["resolved"] == json!(drop_os),
        json!({
            "choice": theme(&d_drop)["choice"],
            "explicit": theme(&d_drop)["explicit"],
            "fallback": drop_evidence,
        }),
    );

    j.step("the CLI's config is never written");
    j.guard(
        "config.json is byte-identical to before the shell opened",
        cli_config(&sandbox) == config_before,
        json!({ "exists": config_before.is_some() }),
    );
    shell.quit();
    j.finish();
}

/// Clicks that change server settings, each read back over the test's own client.
fn server_settings_through_the_ui(
    j: &mut Journey,
    io: &Io,
    client: &RpcClient,
    shell: &mut Shell,
    before: &AppSettings,
) {
    let idle = |d: &Value| {
        d["shell"]["settings"]["store"]["pending"] == json!(0)
            && d["shell"]["settings"]["store"]["sending"] == json!(false)
    };
    let open = |shell: &mut Shell, nav: &str, probe: &str| {
        shell.click(&format!("settings-nav:{nav}"));
        shell
            .wait(SETTLE, |d| {
                painted(d, probe) && d["shell"]["settings"]["store"]["loaded"] == json!(true)
            })
            .0
    };

    j.step("General: three clicks land in order");
    shell.resize(1280.0, 2400.0);
    open_settings(shell);
    let shown = open(shell, "general", "settings:general:recaps");
    let writes = |d: &Value| {
        d["shell"]["settings"]["store"]["writes"]
            .as_u64()
            .unwrap_or(0)
    };
    let start = writes(&shell.dump());
    shell.click("settings:general:default-harness:codex");
    shell.click("settings:general:recaps");
    shell.click("settings:general:recaps");
    shell.click("settings:general:confirm-quit");
    let (settled, d) = shell.wait(SETTLE, |d| idle(d) && writes(d) == start + 4);
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "four writes, one at a time: codex, recaps off then on, confirm-quit flipped",
        shown
            && settled
            && read.providers.default_harness.as_deref() == Some("codex")
            && read.recaps.enabled == before.recaps.enabled
            && read.quit.confirm != before.quit.confirm,
        json!({
            "writes": writes(&d) - start,
            "defaultHarness": read.providers.default_harness,
            "recapsUnchanged": read.recaps.enabled == before.recaps.enabled,
            "confirmFlipped": read.quit.confirm != before.quit.confirm,
        }),
    );

    j.step("General: Re-run setup opens the wizard");
    shell.click("settings:general:rerun-setup");
    let (wizard, d) = shell.wait(SETTLE, |d| d["setup"]["step"] == json!(1));
    let step = d["setup"]["step"].clone();
    shell.click("setup-exit");
    let (back, _) = shell.wait(SETTLE, |d| d["setup"].is_null() && page(d) == "home");
    j.guard(
        "it opens at step 1, and Exit lands on Home",
        wizard && back,
        json!({ "step": step, "back": back }),
    );
    open_settings(shell);

    j.step("Git: a switch and a custom branch prefix typed and committed with Enter");
    let shown = open(shell, "git", "settings:git:archive-on-merge");
    shell.click("settings:git:archive-on-merge");
    shell.click("settings:git:prefix-custom");
    shell.key(select_all());
    shell.type_text("team/");
    shell.key("enter");
    let (settled, _) = shell.wait(SETTLE, |d| {
        idle(d) && d["shell"]["settings"]["page"]["prefix"]["stored"] == json!("team/")
    });
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "the server stores archive-on-merge and the trimmed custom prefix",
        shown
            && settled
            && read.git.archive_on_merge != before.git.archive_on_merge
            && read.git.branch_prefix.as_deref() == Some("team/"),
        json!({ "prefix": read.git.branch_prefix }),
    );

    j.step("Storage: a typed worktree location reaches the server and asks for a restart");
    let running = io
        .handle()
        .block_on(client.worktree_root())
        .expect("worktree_root");
    let shown = open(shell, "storage", "settings:storage:worktree-root");
    let (current, d) = shell.wait(SETTLE, |d| {
        idle(d) && settings_page(d)["restartNeeded"] == json!(false)
    });
    j.guard(
        "a stored ~//wt names the root the server opened, so no restart is offered",
        shown && current && !painted(&d, "settings:storage:restart"),
        json!({ "restartNeeded": settings_page(&d)["restartNeeded"] }),
    );
    let moved = format!("{running}-moved");
    replace_text(shell, "settings:storage:worktree-root", &moved);
    shell.key("enter");
    let (settled, d) = shell.wait(SETTLE, |d| {
        idle(d)
            && settings_page(d)["worktreeRoot"] == json!(moved)
            && painted(d, "settings:storage:restart")
    });
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "the server stores the new location, and the page offers a restart",
        shown && settled && read.worktree_root.as_deref() == Some(moved.as_str()),
        json!({
            "stored": read.worktree_root.as_deref() == Some(moved.as_str()),
            "restartNeeded": settings_page(&d)["restartNeeded"],
        }),
    );

    j.step("Goals: a valid number commits, an invalid one reverts without a write");
    let shown = open(shell, "goals", "settings:goals:iterations");
    let field = |d: &Value| d["shell"]["settings"]["page"]["fields"]["iterations"].clone();
    shell.click("settings:goals:iterations");
    shell.key(select_all());
    shell.type_text("25");
    shell.key("enter");
    let (saved, _) = shell.wait(SETTLE, |d| idle(d) && field(d)["saved"] == json!("25"));
    let after_valid = writes(&shell.dump());
    shell.click("settings:goals:iterations");
    shell.key(select_all());
    shell.type_text("999");
    shell.key("enter");
    let (reverted, d) = shell.wait(SETTLE, |d| field(d)["text"] == json!("25"));
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "25 is stored; 999 is out of range, snaps back, and sends nothing",
        shown && saved && reverted && writes(&d) == after_valid && read.goals.max_iterations == 25,
        json!({ "field": field(&d), "maxIterations": read.goals.max_iterations }),
    );

    j.step("Number fields: arrows and Up/Down step, save, and stop at the bounds");
    type Stored = fn(&AppSettings) -> f64;
    let limits: [(&str, &str, Stored); 4] = [
        ("agentControl", "max-depth", |s| {
            s.agent_control.max_depth.into()
        }),
        ("agentControl", "max-live-children", |s| {
            s.agent_control.max_live_children.into()
        }),
        ("agentControl", "max-agent-hops", |s| {
            s.agent_control.max_agent_hops.into()
        }),
        ("lead", "lead:max-live-children", |s| {
            s.agent_control.lead().max_live_children.into()
        }),
    ];
    for (nav, name, stored) in limits {
        let id = format!("settings:agent-control:{name}");
        let shown = open(shell, nav, &id);
        let start = stored(&io.handle().block_on(server_settings(j, client)));
        let acts = [
            (Act::Arrow("up"), start + 1.0),
            (Act::Arrow("down"), start),
            (Act::Type("50"), 50.0),
            (Act::Arrow("up"), 50.0),
            (Act::Arrow("down"), 49.0),
            (Act::Type("1"), 1.0),
            (Act::Arrow("down"), 1.0),
            (Act::Arrow("up"), 2.0),
            (Act::Key("up"), 3.0),
            (Act::Key("down"), 2.0),
            (Act::Type("999"), 2.0),
            (Act::Draft("7.5", "up"), 8.0),
            (Act::Draft("7.5", "down"), 7.0),
        ];
        let (ok, seen) = drive_number(io, j, shell, client, (&id, name), stored, &acts);
        j.guard(
            &format!("{name}: arrows and keys step by one, stop at 1 and 50, and save"),
            shown && ok,
            json!({ "stored": seen }),
        );
    }
    let shown = open(shell, "goals", "settings:goals:iterations");
    let (ok, seen) = drive_number(
        io,
        j,
        shell,
        client,
        ("settings:goals:iterations", "iterations"),
        |s| s.goals.max_iterations.into(),
        &[
            (Act::Arrow("up"), 26.0),
            (Act::Type("200"), 200.0),
            (Act::Arrow("up"), 200.0),
            (Act::Arrow("down"), 199.0),
        ],
    );
    j.guard(
        "Goals iterations: the arrows step and stop at 200",
        shown && ok,
        json!({ "stored": seen }),
    );
    let (ok, seen) = drive_number(
        io,
        j,
        shell,
        client,
        ("settings:goals:budget", "budget"),
        |s| s.goals.max_cost_usd,
        &[
            (Act::Type("0.02"), 0.02),
            (Act::Arrow("down"), 0.01),
            (Act::Arrow("down"), 0.01),
            (Act::Arrow("up"), 0.02),
            (Act::Arrow("up"), 0.03),
        ],
    );
    j.guard(
        "Goals budget: the arrows step by a cent and stop at one",
        ok,
        json!({ "stored": seen }),
    );

    let mut configured = io
        .handle()
        .block_on(client.get_app_settings())
        .expect("settings");
    configured.providers.codex.selected_models = vec!["gpt-6.2-sol".into(), "gpt-6.1".into()];
    configured.providers.codex.default_model = Some("gpt-6.2-sol".into());
    io.handle()
        .block_on(client.set_app_settings(configured))
        .expect("configure Codex catalog");
    j.step("Lead Engineer: the harness picker defaults to Claude and saves Codex");
    let shown = open(shell, "lead", "settings:agent-control:lead:harness:claude");
    let d_before = shell.dump();
    let default_claude = settings_page(&d_before)["lead"]["harness"] == json!("claude")
        && painted(&d_before, "settings:agent-control:lead:harness:codex");
    let start = writes(&d_before);
    shell.click("settings:agent-control:lead:harness:codex");
    let (to_codex, d_codex) = shell.wait(SETTLE, |d| {
        idle(d) && writes(d) == start + 1 && settings_page(d)["lead"]["harness"] == json!("codex")
    });
    let server_codex = io
        .handle()
        .block_on(server_settings(j, client))
        .agent_control
        .lead()
        .harness;
    let model_picker = "settings:agent-control:lead:model";
    shell.click(model_picker);
    let (codex_models, model_dump) = shell.wait(SETTLE, |d| {
        painted(d, &format!("{model_picker}:gpt-6.2-sol"))
            && painted(d, &format!("{model_picker}:gpt-6.1"))
    });
    assert!(codex_models);
    assert!(!painted(&model_dump, &format!("{model_picker}:sonnet")));
    shell.click(&format!("{model_picker}:"));
    shell.click("settings:agent-control:lead:harness:claude");
    let (back_claude, d_claude) = shell.wait(SETTLE, |d| {
        idle(d) && writes(d) == start + 2 && settings_page(d)["lead"]["harness"] == json!("claude")
    });
    let server_claude = io
        .handle()
        .block_on(server_settings(j, client))
        .agent_control
        .lead()
        .harness;
    j.guard(
        "Lead harness defaults to claude and persists switches through set_app_settings",
        shown
            && default_claude
            && to_codex
            && server_codex == Some(Harness::Codex)
            && back_claude
            && server_claude == Some(Harness::Claude),
        json!({
            "default": settings_page(&d_before)["lead"]["harness"],
            "codex": settings_page(&d_codex)["lead"]["harness"],
            "back": settings_page(&d_claude)["lead"]["harness"],
        }),
    );

    j.step("Agent access and Notifications");
    open(shell, "agentControl", "settings:agent-control:access");
    shell.click("settings:agent-control:access");
    shell.click("settings:agent-control:access:read");
    open(shell, "notifications", "settings:notifications:sound");
    shell.click("settings:notifications:sound");
    let (settled, _) = shell.wait(SETTLE, idle);
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "Read access and sound off reach the server",
        settled
            && read.agent_control.level.as_str() == "read"
            && read.notifications.sound != before.notifications.sound,
        json!({ "level": read.agent_control.level.as_str() }),
    );

    j.step("Keyboard: unbinding Search frees its chord at once");
    let (_, opened) = shell.chord("search.open");
    shell.key("escape");
    open(shell, "keyboard", "settings:keyboard:search.open:unbind");
    shell.click("settings:keyboard:search.open:unbind");
    let (unbound, _) = shell.wait(SETTLE, |d| {
        idle(d) && d["shell"]["settings"]["page"]["bound"]["search.open"] == json!([])
    });
    let (_, still) = shell.chord("search.open");
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "the chord opened Search before, does nothing after, and the server stores the unbind",
        opened && unbound && !still && read.keybindings.overrides.get("search.open") == Some(&None),
        json!({ "before": opened, "after": still }),
    );
    shell.click("settings:keyboard:search.open:reset");
    let (reset, _) = shell.wait(SETTLE, |d| {
        idle(d) && d["shell"]["settings"]["page"]["overrides"]["search.open"].is_null()
    });
    let (_, back) = shell.chord("search.open");
    shell.key("escape");
    j.guard("Reset rebinds it", reset && back, json!({ "after": back }));

    j.step("Harnesses: open_settings lands on a harness tab, and its switch writes");
    shell.nav(|n, _, cx| {
        n.open_settings(
            hyprlayer_desktop::features::settings::Section::Harnesses,
            Some(hyprlayer_desktop::features::settings::HarnessTab::Codex),
            cx,
        )
    });
    let (codex, d) = shell.wait(SETTLE, |d| {
        section(d) == "harnesses" && d["shell"]["settings"]["harness"] == json!("codex")
    });
    j.guard(
        "the Codex tab is selected",
        codex && painted(&d, "settings:harness:codex"),
        json!({ "harness": d["shell"]["settings"]["harness"] }),
    );
    shell.click("settings:harness:claude");
    let (claude, _) = shell.wait(SETTLE, |d| painted(d, "settings:harness:claude:plan-mode"));
    shell.click("settings:harness:claude:plan-mode");
    let (settled, _) = shell.wait(SETTLE, idle);
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "Default to plan mode reaches the server",
        claude
            && settled
            && read.providers.claude.default_plan_mode != before.providers.claude.default_plan_mode,
        json!({}),
    );

    j.step("Harnesses: Commit & Ship is edited on the default harness's tab and linked elsewhere");
    shell.click("settings:harness:codex");
    let (row, d) = shell.wait(SETTLE, |d| {
        settings_page(d)["codex"]["commitShip"] == json!("row")
            && painted(d, "settings:harness:codex:commit-model")
    });
    let codex = settings_page(&d)["codex"]["commitShip"].clone();
    shell.click("settings:harness:claude");
    let link = "settings:harness:claude:commit-ship:general";
    let (pointer, d) = shell.wait(SETTLE, |d| {
        settings_page(d)["claude"]["commitShip"] == json!("pointer") && painted(d, link)
    });
    let claude = settings_page(&d)["claude"]["commitShip"].clone();
    shell.click(link);
    let (general, _) = shell.wait(SETTLE, |d| section(d) == "general");
    j.guard(
        "Codex, the default harness, shows the row; Claude's Change in General opens General",
        row && pointer && general,
        json!({ "codex": codex, "claude": claude, "general": general }),
    );
    shell.nav(|n, _, cx| {
        n.open_settings(
            hyprlayer_desktop::features::settings::Section::Harnesses,
            Some(hyprlayer_desktop::features::settings::HarnessTab::Claude),
            cx,
        )
    });
    shell.wait(SETTLE, |d| painted(d, "settings:harness:claude:login"));

    j.step("Harnesses: Run claude login opens a sign-in terminal, and Escape closes it");
    shell.click("settings:harness:claude:login");
    let (open, _) = shell.wait(SETTLE, |d| painted(d, "settings:harness:login:terminal"));
    shell.key("escape");
    let (closed, _) = shell.wait(SETTLE, |d| !painted(d, "settings:harness:login:terminal"));
    j.guard(
        "the sign-in dialog opens its terminal, then closes",
        open && closed,
        json!({ "opened": open, "closed": closed }),
    );
}

/// The settings chord opens quick settings, whose All settings link opens the page.
fn open_settings(shell: &mut Shell) -> bool {
    let (_, handled) = shell.chord("nav.settings");
    let link = "quick-settings:link:all-settings";
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, link));
    handled && shown && shell.click(link)
}

fn settings_store_of(shell: &Shell) -> Entity<Settings> {
    shell.cx.read(|cx| {
        shell
            .desktop
            .read(cx)
            .navigation
            .read(cx)
            .services
            .settings
            .clone()
    })
}

fn settings_store(shell: &mut Shell) -> (Entity<Navigation>, Entity<Settings>) {
    shell.cx.read(|cx| {
        let nav = shell.desktop.read(cx).navigation.clone();
        let store = nav.read(cx).services.settings.clone();
        (nav, store)
    })
}

fn settings_store_idle(store: &Entity<Settings>, shell: &Shell) -> bool {
    store.read_with(&shell.cx, |s, _| s.pending() == 0 && s.view().is_some())
}

/// `store::write` with the Binaries tab's RPC; the cell holds whether it landed once it has.
fn override_ollama(shell: &mut Shell, path: Option<String>) -> Rc<Cell<Option<bool>>> {
    let landed = Rc::new(Cell::new(None));
    let (nav, settings) = settings_store(shell);
    let done = landed.clone();
    shell.cx.update(|cx| {
        nav.update(cx, |_, cx| {
            store::write(
                &settings,
                move |c| async move { c.set_binary_override(BinaryKind::Ollama, path).await },
                move |_: &mut Navigation, result, _| done.set(Some(result.is_ok())),
                cx,
            )
        })
    });
    landed
}

/// Polls the shell until `done` holds or `SETTLE` passes, for state the dump doesn't carry.
fn until(shell: &mut Shell, done: impl Fn(&Shell) -> bool) -> bool {
    let deadline = Instant::now() + SETTLE;
    loop {
        shell.dump();
        if done(shell) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        shell.wait(Duration::from_millis(100), |_| false);
    }
}

/// WHY: `/wt` is full on Unix and not on Windows (`C:\wt` the reverse), so the page must judge a
/// path by the server's platform, read off the root it reported, not by every platform at once.
#[test]
fn gpui_storage_paths() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_storage_paths", &sandbox);
    let foreign = |name: &str| {
        if cfg!(windows) {
            format!("/{name}")
        } else {
            format!(r"C:\{name}")
        }
    };
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let settings_path = sandbox.app_config.join("settings.json");
    let mut seeded = sandbox.read_json(&settings_path);
    seeded["worktreeRoot"] = json!(foreign("wt"));
    std::fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&seeded).expect("encode settings"),
    )
    .expect("seed a worktree location an older server accepted");
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open(&io, &sandbox);
    let idle = |d: &Value| {
        d["shell"]["settings"]["store"]["pending"] == json!(0)
            && d["shell"]["settings"]["store"]["sending"] == json!(false)
    };
    let writes = |d: &Value| {
        d["shell"]["settings"]["store"]["writes"]
            .as_u64()
            .unwrap_or(0)
    };

    j.step("a stored location the server cannot use opens its default and asks for no restart");
    let running = io
        .handle()
        .block_on(client.worktree_root())
        .expect("worktree_root");
    shell.resize(1280.0, 1200.0);
    let opened = open_settings(&mut shell) && shell.click("settings-nav:storage");
    let (shown, d) = shell.wait(SETTLE, |d| {
        painted(d, "settings:storage:worktree-root")
            && d["shell"]["settings"]["store"]["loaded"] == json!(true)
            && idle(d)
            && settings_page(d)["invalid"]["worktreeRoot"] == json!(true)
    });
    j.guard(
        "the server opened its default, and the page marks the stored path and offers no restart",
        opened
            && shown
            && running != foreign("wt")
            && settings_page(&d)["restartNeeded"] == json!(false)
            && !painted(&d, "settings:storage:restart"),
        json!({
            "openedDefault": running != foreign("wt"),
            "invalid": settings_page(&d)["invalid"]["worktreeRoot"],
            "restartNeeded": settings_page(&d)["restartNeeded"],
        }),
    );

    j.step("typing a path the server cannot use is refused in the field, with no write");
    let start = writes(&shell.dump());
    let typed = replace_text(&mut shell, "settings:storage:repos-root", &foreign("repos"));
    shell.key("enter");
    let (refused, d) = shell.wait(SETTLE, |d| {
        idle(d) && settings_page(d)["invalid"]["reposRoot"] == json!(true)
    });
    let read = io.handle().block_on(server_settings(&mut j, &client));
    j.guard(
        "the field is marked, nothing is sent, and the server keeps its default",
        typed && refused && writes(&d) == start && read.repos_root.is_none(),
        json!({
            "invalid": settings_page(&d)["invalid"]["reposRoot"],
            "written": writes(&d) != start,
            "stored": read.repos_root.is_some(),
        }),
    );

    j.step("a path the server can use is saved");
    let typed = replace_text(&mut shell, "settings:storage:repos-root", "~/repos-moved");
    shell.key("enter");
    let (saved, d) = shell.wait(SETTLE, |d| {
        idle(d)
            && settings_page(d)["reposRoot"] == json!("~/repos-moved")
            && settings_page(d)["invalid"]["reposRoot"] == json!(false)
    });
    let read = io.handle().block_on(server_settings(&mut j, &client));
    j.guard(
        "the server stores it and the field is not marked",
        typed && saved && read.repos_root.as_deref() == Some("~/repos-moved"),
        json!({
            "invalid": settings_page(&d)["invalid"]["reposRoot"],
            "stored": read.repos_root,
        }),
    );

    j.step("a path the server can't save goes back with its reason");
    let blocked = sandbox.app_config.join("settings.json.tmp");
    std::fs::create_dir(&blocked).expect("block the settings write");
    let typed = replace_text(&mut shell, "settings:storage:repos-root", "~/repos-unsaved");
    shell.key("enter");
    let (told, d) = shell.wait(SETTLE, |d| idle(d) && painted(d, "settings:storage:error"));
    std::fs::remove_dir(&blocked).expect("unblock the settings write");
    let read = io.handle().block_on(server_settings(&mut j, &client));
    j.guard(
        "the page says why, and the stored path stays",
        typed && told && read.repos_root.as_deref() == Some("~/repos-moved"),
        json!({ "shown": painted(&d, "settings:storage:error"), "stored": read.repos_root }),
    );

    if cfg!(windows) {
        let typed = replace_text(&mut shell, "settings:storage:repos-root", r"\\server");
        shell.key("enter");
        let (refused, _) = shell.wait(SETTLE, |d| {
            idle(d) && settings_page(d)["invalid"]["reposRoot"] == json!(true)
        });
        assert!(
            typed && refused,
            "a server with no share is refused in the field"
        );
    }

    let open_storage = |shell: &mut Shell| {
        shell.resize(1280.0, 1200.0);
        let (connected, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
        let opened = connected && open_settings(shell) && shell.click("settings-nav:storage");
        let (shown, d) = shell.wait(SETTLE, |d| {
            painted(d, "settings:storage:worktree-root")
                && d["shell"]["settings"]["store"]["loaded"] == json!(true)
                && !settings_page(d)["runningRoot"].is_null()
                && idle(d)
        });
        (opened && shown, d)
    };
    let save_worktree = |shell: &mut Shell, path: &str| {
        let typed = replace_text(shell, "settings:storage:worktree-root", path);
        shell.key("enter");
        let (saved, d) = shell.wait(SETTLE, |d| {
            idle(d) && settings_page(d)["worktreeRoot"] == json!(path)
        });
        (typed && saved, d)
    };
    let write_settings = |worktree_root: &str, repos_root: Option<&str>| {
        let mut s = sandbox.read_json(&settings_path);
        s["worktreeRoot"] = json!(worktree_root);
        s["reposRoot"] = match repos_root {
            Some(r) => json!(r),
            None => Value::Null,
        };
        std::fs::write(
            &settings_path,
            serde_json::to_vec_pretty(&s).expect("encode settings"),
        )
        .expect("write storage settings");
    };

    j.step("an older server that sends no platform still validates by its root's shape");
    shell.link().hide_os();
    shell = shell.reopen(&io, &sandbox);
    let (opened, _) = open_storage(&mut shell);
    let start = writes(&shell.dump());
    let typed = replace_text(
        &mut shell,
        "settings:storage:repos-root",
        &foreign("legacy-foreign"),
    );
    shell.key("enter");
    let (refused, d_bad) = shell.wait(SETTLE, |d| {
        idle(d) && settings_page(d)["invalid"]["reposRoot"] == json!(true)
    });
    let foreign_written = writes(&d_bad) != start;
    let typed_ok = replace_text(&mut shell, "settings:storage:repos-root", "~/repos-legacy");
    shell.key("enter");
    let (saved, d_ok) = shell.wait(SETTLE, |d| {
        idle(d)
            && settings_page(d)["reposRoot"] == json!("~/repos-legacy")
            && settings_page(d)["invalid"]["reposRoot"] == json!(false)
    });
    let read = io.handle().block_on(server_settings(&mut j, &client));
    j.guard(
        "without a reported platform, the page falls back to the root's shape",
        opened
            && typed
            && refused
            && !foreign_written
            && typed_ok
            && saved
            && read.repos_root.as_deref() == Some("~/repos-legacy"),
        json!({
            "foreignRefused": refused,
            "foreignWritten": foreign_written,
            "validSaved": saved && settings_page(&d_ok)["invalid"]["reposRoot"] == json!(false),
        }),
    );

    j.step("the page follows the server's reported platform even when the root looks like another");
    let other_os = if cfg!(windows) { "linux" } else { "windows" };
    shell.link().spoof_os(other_os);
    shell = shell.reopen(&io, &sandbox);
    let (opened, _) = open_storage(&mut shell);
    let native_other = sandbox.home.join("repos-other").display().to_string();
    let start = writes(&shell.dump());
    let typed = replace_text(&mut shell, "settings:storage:repos-root", &native_other);
    shell.key("enter");
    let (refused, d) = shell.wait(Duration::from_secs(3), |d| {
        idle(d) && settings_page(d)["invalid"]["reposRoot"] == json!(true)
    });
    j.guard(
        "a path valid for the root's shape is refused when the server reports the other platform",
        opened && typed && refused && writes(&d) == start,
        json!({
            "invalid": settings_page(&d)["invalid"]["reposRoot"],
            "written": writes(&d) != start,
        }),
    );

    j.step(
        "a server opened on //srv/share validates by its real platform and matches UNC spellings",
    );
    shell.link().restore_os();
    io.handle().block_on(server.shutdown(&client));
    write_settings("//srv/share", None);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let running_unc = io
        .handle()
        .block_on(client.worktree_root())
        .expect("worktree_root");
    shell = shell.reopen(&io, &sandbox);
    let (opened, _) = open_storage(&mut shell);
    let start = writes(&shell.dump());
    let typed_bad = replace_text(
        &mut shell,
        "settings:storage:repos-root",
        &foreign("unc-foreign"),
    );
    shell.key("enter");
    let (refused, d_bad) = shell.wait(Duration::from_secs(3), |d| {
        idle(d) && settings_page(d)["invalid"]["reposRoot"] == json!(true)
    });
    let foreign_written = writes(&d_bad) != start;
    let native_unc = sandbox.home.join("repos-unc").display().to_string();
    let typed_ok = replace_text(&mut shell, "settings:storage:repos-root", &native_unc);
    shell.key("enter");
    let (saved, d_ok) = shell.wait(Duration::from_secs(5), |d| {
        idle(d)
            && settings_page(d)["reposRoot"] == json!(native_unc)
            && settings_page(d)["invalid"]["reposRoot"] == json!(false)
    });
    let read = io.handle().block_on(server_settings(&mut j, &client));
    let native_saved = saved && read.repos_root.as_deref() == Some(native_unc.as_str());
    j.guard(
        "a //srv/share worktree root still accepts this platform's paths and refuses foreign ones",
        opened
            && running_unc == "//srv/share"
            && typed_bad
            && refused
            && !foreign_written
            && typed_ok
            && native_saved
            && settings_page(&d_ok)["invalid"]["reposRoot"] == json!(false),
        json!({
            "runningIsUncSlash": running_unc == "//srv/share",
            "foreignRefused": refused,
            "foreignWritten": foreign_written,
            "nativeSaved": native_saved,
        }),
    );

    let (equiv_unc, distinct_unc, other_unc) = if cfg!(windows) {
        (r"\\?\UNC\SRV\Share", r"C:\srv\share", r"\\srv\other")
    } else {
        ("/srv//share/.", "/SRV/share", "/srv/other")
    };
    let (ok_eq, d_eq) = save_worktree(&mut shell, equiv_unc);
    let eq_no_restart = ok_eq
        && settings_page(&d_eq)["restartNeeded"] == json!(false)
        && !painted(&d_eq, "settings:storage:restart");
    let (ok_dist, d_dist) = save_worktree(&mut shell, distinct_unc);
    let dist_restart = ok_dist
        && settings_page(&d_dist)["restartNeeded"] == json!(true)
        && painted(&d_dist, "settings:storage:restart");
    let (ok_other, d_other) = save_worktree(&mut shell, other_unc);
    let other_restart = ok_other
        && settings_page(&d_other)["restartNeeded"] == json!(true)
        && painted(&d_other, "settings:storage:restart");
    j.guard(
        "equivalent spellings of the running root ask for no restart, while different folders do",
        eq_no_restart && dist_restart && other_restart,
        json!({
            "equivalentNoRestart": eq_no_restart,
            "distinctNeedsRestart": dist_restart,
            "otherFolderNeedsRestart": other_restart,
        }),
    );

    j.step("equivalent spellings of the worktree root clear the restart prompt without equating different folders");
    io.handle().block_on(server.shutdown(&client));
    let wt_dir = sandbox.home.join("wt-case").display().to_string();
    write_settings(&wt_dir, None);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let running_case = io
        .handle()
        .block_on(client.worktree_root())
        .expect("worktree_root");
    shell = shell.reopen(&io, &sandbox);
    let (opened, _) = open_storage(&mut shell);
    let (same_no_restart, diff_restart) = if cfg!(windows) {
        let flipped_drive = flip_windows_drive(&running_case);
        let verbatim = format!(r"\\?\{}", running_case.replace("wt-case", "WT-CASE"));
        let (ok_flip, d_flip) = save_worktree(&mut shell, &flipped_drive);
        let flip_ok = ok_flip
            && settings_page(&d_flip)["restartNeeded"] == json!(false)
            && !painted(&d_flip, "settings:storage:restart");
        let (ok_verb, d_verb) = save_worktree(&mut shell, &verbatim);
        let verb_ok = ok_verb
            && settings_page(&d_verb)["restartNeeded"] == json!(false)
            && !painted(&d_verb, "settings:storage:restart");
        io.handle().block_on(server.shutdown(&client));
        let server_v = io.handle().block_on(Server::start(&sandbox));
        let client_v = server_v.client();
        let running_v = io
            .handle()
            .block_on(client_v.worktree_root())
            .expect("worktree_root");
        shell = shell.reopen(&io, &sandbox);
        let (opened_v, _) = open_storage(&mut shell);
        let (ok_plain, d_plain) = save_worktree(&mut shell, &flipped_drive);
        let plain_ok = opened_v
            && running_v.starts_with(r"\\?\")
            && ok_plain
            && settings_page(&d_plain)["restartNeeded"] == json!(false)
            && !painted(&d_plain, "settings:storage:restart");
        let forward_verbatim = format!("//?/{}", wt_dir.replace('\\', "/"));
        let (ok_fwd, d_fwd) = save_worktree(&mut shell, &forward_verbatim);
        let fwd_restart = ok_fwd
            && settings_page(&d_fwd)["restartNeeded"] == json!(true)
            && painted(&d_fwd, "settings:storage:restart");
        let wt_other = sandbox.home.join("wt-other").display().to_string();
        let (ok_other, d_other) = save_worktree(&mut shell, &wt_other);
        let other_ok = ok_other
            && settings_page(&d_other)["restartNeeded"] == json!(true)
            && painted(&d_other, "settings:storage:restart");
        io.handle().block_on(server_v.shutdown(&client_v));
        (
            opened && flip_ok && verb_ok && plain_ok,
            fwd_restart && other_ok,
        )
    } else {
        let redundant = format!("{running_case}//.");
        let (ok_same, d_same) = save_worktree(&mut shell, &redundant);
        let same_ok = ok_same
            && settings_page(&d_same)["restartNeeded"] == json!(false)
            && !painted(&d_same, "settings:storage:restart");
        let upper = running_case.replace("wt-case", "WT-CASE");
        let (ok_upper, d_upper) = save_worktree(&mut shell, &upper);
        let upper_restart = ok_upper
            && settings_page(&d_upper)["restartNeeded"] == json!(true)
            && painted(&d_upper, "settings:storage:restart");
        let wt_other = sandbox.home.join("wt-other").display().to_string();
        let (ok_other, d_other) = save_worktree(&mut shell, &wt_other);
        let other_ok = ok_other
            && settings_page(&d_other)["restartNeeded"] == json!(true)
            && painted(&d_other, "settings:storage:restart");
        io.handle().block_on(server.shutdown(&client));
        (opened && same_ok, upper_restart && other_ok)
    };
    j.guard(
        "same-folder spellings ask for no restart, while a different folder asks for one",
        same_no_restart && diff_restart,
        json!({
            "sameFolderNoRestart": same_no_restart,
            "differentFolderRestart": diff_restart,
        }),
    );
    shell.quit();
    j.finish();
}

fn flip_windows_drive(path: &str) -> String {
    let mut chars = path.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() => {
            format!("{}{}", c.to_ascii_lowercase(), chars.as_str())
        }
        Some(c) if c.is_ascii_lowercase() => {
            format!("{}{}", c.to_ascii_uppercase(), chars.as_str())
        }
        _ => path.to_string(),
    }
}
