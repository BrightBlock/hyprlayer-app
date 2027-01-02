//! Settings through the GPUI shell: all eight themes and zoom, which persist across a relaunch,
//! and server settings changed by clicks and read back over an independent client
//! (`settings_persistence`). The CLI's `config.json` is never written. Needs `--features gpui`.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity};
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

fn volt_colors_report(shell: &Shell, mode_name: &str) -> (bool, Value) {
    let expected_mode = if mode_name == "dark" {
        UiMode::Dark
    } else {
        UiMode::Light
    };
    shell.cx.read(|cx| {
        let expected_tokens = Tokens::volt(expected_mode);
        let mode_match = ui_mode(cx) == expected_mode;
        let tokens_match = token_palette(ui_tokens(cx)) == token_palette(expected_tokens);
        let terminal_match = shell.desktop.read(cx).connection.read(cx).terminal_theme()
            == terminal_theme::for_volt(&expected_tokens);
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
    #[cfg(feature = "render-capture")]
    if std::env::var("HYPRLAYER_CAPTURE_VOLT").is_ok() {
        volt_capture::run(&io);
        return;
    }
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
    let project = io
        .handle()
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

    j.step(
        "an Omarchy desktop opens in Volt on frame 1 and ignores Omarchy reloads while unpicked",
    );
    let (ready, d) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let init_os = if theme(&d)["mode"] == json!("dark") {
        "dark"
    } else {
        "light"
    };
    let (init_volt_ok, init_volt_evidence) = volt_colors_report(&shell, init_os);
    let init_frames = shell.cx.read(hyprlayer_ui::theme::frame_themes);
    let init_frame1_volt = init_frames
        .first()
        .is_some_and(|f| f.frame == 1 && f.choice == "volt" && f.resolved == "volt");
    let init_bad = frame_mismatches(&init_frames);
    j.guard(
        "a user who never picked a theme opens in Volt on frame 1 even when Omarchy is installed",
        ready
            && init_volt_ok
            && init_frame1_volt
            && init_bad.is_empty()
            && theme(&d)["choice"] == json!("volt")
            && theme(&d)["explicit"] == json!(false)
            && theme(&d)["resolved"] == json!("volt")
            && theme(&d)["omarchy"] == json!("tokyo-night"),
        json!({
            "theme": theme(&d),
            "frame1Volt": init_frame1_volt,
            "bad": init_bad,
            "volt": init_volt_evidence,
        }),
    );

    let mut last_renders = shell.dump()["renders"].as_u64().unwrap_or(0);
    for _ in 0..10 {
        let (_, d) = shell.wait(Duration::from_secs(2), |_| false);
        let now = d["renders"].as_u64().unwrap_or(0);
        if now == last_renders {
            break;
        }
        last_renders = now;
    }
    let renders_before = shell.dump()["renders"].as_u64().unwrap_or(0);
    stage_omarchy_theme(&omarchy_dir, "flexoki-light");
    let (saw_flexoki, d_flexoki) =
        shell.wait(SETTLE, |d| theme(d)["omarchy"] == json!("flexoki-light"));
    let renders_after_flexoki = d_flexoki["renders"].as_u64().unwrap_or(0);
    stage_omarchy_theme(&omarchy_dir, "tokyo-night");
    let (saw_tokyo, d_tokyo) = shell.wait(SETTLE, |d| theme(d)["omarchy"] == json!("tokyo-night"));
    let renders_after_tokyo = d_tokyo["renders"].as_u64().unwrap_or(0);
    j.guard(
        "changing the Omarchy theme while in Volt keeps Volt and repaints nothing",
        saw_flexoki
            && saw_tokyo
            && renders_after_flexoki == renders_before
            && renders_after_tokyo == renders_before
            && theme(&d_flexoki)["choice"] == json!("volt")
            && theme(&d_flexoki)["explicit"] == json!(false)
            && theme(&d_flexoki)["resolved"] == json!("volt")
            && theme(&d_tokyo)["choice"] == json!("volt")
            && theme(&d_tokyo)["resolved"] == json!("volt"),
        json!({
            "repaintsOnFlexoki": renders_after_flexoki.saturating_sub(renders_before),
            "repaintsOnTokyo": renders_after_tokyo.saturating_sub(renders_before),
            "themeAfter": theme(&d_tokyo),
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

    j.step("each of the nine themes applies from Appearance");
    shell.click("settings-nav:appearance");
    let (shown, d) = shell.wait(SETTLE, |d| painted(d, "settings:theme:matrix"));
    let offered: Vec<Value> = settings_page(&d)["themes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| t["id"].clone())
        .collect();
    j.guard(
        "all nine are offered, Volt and Omarchy included, in THEMES' order",
        shown
            && offered
                == [
                    "volt",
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
        let (code_number, code_constant, warn_hex) = shell.cx.read(|cx| {
            let ht = &gpui_component::Theme::global(cx).highlight_theme;
            let color_of = |name: &str| {
                ht.style(name)
                    .and_then(|s| s.color)
                    .map(hyprlayer_ui::theme::rgb_hex)
            };
            (
                color_of("number"),
                color_of("constant"),
                hyprlayer_ui::theme::rgb_hex(hyprlayer_ui::theme::tokens(cx).warn),
            )
        });
        let code_literals_match_warn = code_number.as_deref() == Some(warn_hex.as_str())
            && code_constant.as_deref() == Some(warn_hex.as_str());
        j.guard(
            &format!("{id} paints its palette"),
            clicked
                && applied
                && t["explicit"] == json!(true)
                && t["resolved"] == json!(resolved)
                && t["surface"].as_str().map(str::to_lowercase) == surface
                && t["accent"].as_str().map(str::to_lowercase) == accent
                && t["titleBar"] == t["surface"]
                && code_literals_match_warn,
            json!({ "theme": t, "codeLiteralsMatchWarn": code_literals_match_warn }),
        );
    }
    shell.click("settings:theme:volt");
    let (volt_picked, d_volt) = shell.wait(SETTLE, |d| theme(d)["choice"] == json!("volt"));
    let volt_os = if theme(&d_volt)["mode"] == json!("dark") {
        "dark"
    } else {
        "light"
    };
    let (volt_ok, volt_ev) = volt_colors_report(&shell, volt_os);
    j.guard(
        "Volt follows the OS appearance, and an explicit pick stops Omarchy taking over",
        volt_picked
            && volt_ok
            && theme(&d_volt)["resolved"] == json!("volt")
            && theme(&d_volt)["explicit"] == json!(true),
        json!({
            "resolved": theme(&d_volt)["resolved"],
            "explicit": theme(&d_volt)["explicit"],
            "colors": volt_ev,
        }),
    );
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

    j.step("explicit Omarchy follows live reloads, falls back on uninstall without losing the pick, and resumes on restore");
    shell.click("settings-nav:appearance");
    let (appearance_open, _) = shell.wait(SETTLE, |d| painted(d, "settings:theme:omarchy"));
    let picked = shell.click("settings:theme:omarchy");
    let (omarchy_active, d) = shell.wait(SETTLE, |d| {
        theme(d)["choice"] == json!("omarchy")
            && theme(d)["explicit"] == json!(true)
            && theme(d)["resolved"] == json!("omarchy")
    });
    let (tokyo_ok, tokyo_evidence) = omarchy_colors_report(&shell, &palette);
    j.guard(
        "Omarchy paints every UI token, component color, and terminal ANSI palette for tokyo-night",
        appearance_open && picked && omarchy_active && tokyo_ok,
        tokyo_evidence,
    );

    shell.cx.update(hyprlayer_ui::theme::clear_frame_themes);
    stage_omarchy_theme(&omarchy_dir, "flexoki-light");
    let flexoki_palette = omarchy::status(Some(&omarchy_dir))
        .theme
        .expect("flexoki-light fixture resolves");
    let (reloaded, d_flex) = shell.wait(SETTLE, |d| {
        theme(d)["omarchy"] == json!("flexoki-light") && theme(d)["mode"] == json!("light")
    });
    let (flexoki_ok, flexoki_evidence) = omarchy_colors_report(&shell, &flexoki_palette);
    let flex_bad = frame_mismatches(&shell.cx.read(hyprlayer_ui::theme::frame_themes));
    j.guard(
        "live reload applies flexoki-light in light mode across UI tokens, chrome, and terminal colors",
        reloaded
            && flexoki_ok
            && flex_bad.is_empty()
            && theme(&d_flex)["choice"] == json!("omarchy")
            && theme(&d_flex)["explicit"] == json!(true)
            && theme(&d_flex)["resolved"] == json!("omarchy")
            && theme(&d_flex)["surface"] == json!("#fffcf0")
            && theme(&d_flex)["panel"] == json!("#f2efe4")
            && theme(&d_flex)["ink"] == json!("#100f0f")
            && theme(&d_flex)["accent"] == json!("#205ea6")
            && theme(&d_flex)["titleBar"] == json!("#fffcf0"),
        json!({
            "theme": theme(&d_flex),
            "bad": flex_bad,
            "colors": flexoki_evidence,
        }),
    );

    std::fs::remove_file(omarchy_dir.join("theme.name")).expect("remove Omarchy theme.name");
    let (dropped, d_drop) = shell.wait(SETTLE, |d| theme(d)["omarchy"].is_null());
    let drop_os = if theme(&d_drop)["mode"] == json!("dark") {
        "dark"
    } else {
        "light"
    };
    let (drop_ok, drop_evidence) = os_fallback_report(&shell, drop_os);
    stage_omarchy_theme(&omarchy_dir, "tokyo-night");
    let (resumed, d_resumed) = shell.wait(SETTLE, |d| {
        theme(d)["omarchy"] == json!("tokyo-night") && theme(d)["resolved"] == json!("omarchy")
    });
    let (resumed_ok, _) = omarchy_colors_report(&shell, &palette);
    j.guard(
        "an explicit Omarchy selection retains its choice, falls back on uninstall, and resumes on restore",
        dropped
            && drop_ok
            && resumed
            && resumed_ok
            && theme(&d)["resolved"] == json!("omarchy")
            && theme(&d_drop)["choice"] == json!("omarchy")
            && theme(&d_drop)["explicit"] == json!(true)
            && theme(&d_drop)["resolved"] == json!(drop_os)
            && theme(&d_resumed)["choice"] == json!("omarchy")
            && theme(&d_resumed)["explicit"] == json!(true)
            && theme(&d_resumed)["resolved"] == json!("omarchy"),
        json!({
            "choice": theme(&d_drop)["choice"],
            "explicit": theme(&d_drop)["explicit"],
            "fallback": drop_evidence,
            "resumed": theme(&d_resumed)["resolved"],
        }),
    );

    j.step("the CLI's config is never written");
    j.guard(
        "config.json is byte-identical to before the shell opened",
        cli_config(&sandbox) == config_before,
        json!({ "exists": config_before.is_some() }),
    );

    j.step("a new install opens in Volt and follows OS light and dark");
    let state_path = sandbox.root.join("desktop/config/native-client-state.json");
    shell.quit();
    let _ = std::fs::remove_file(&state_path);
    let mut fresh = Shell::open_with(&io, &sandbox, "proxy-3", None);
    let (fresh_ready, d_light) =
        fresh.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let (fresh_light_ok, _) = volt_colors_report(&fresh, "light");
    fresh.cx.update(|cx| {
        fresh
            .desktop
            .update(cx, |d, cx| d.set_os_appearance(UiMode::Dark, cx));
    });
    let (flipped_dark, d_dark) = fresh.wait(SETTLE, |d| theme(d)["mode"] == json!("dark"));
    let (fresh_dark_ok, _) = volt_colors_report(&fresh, "dark");
    fresh.cx.update(|cx| {
        fresh
            .desktop
            .update(cx, |d, cx| d.set_os_appearance(UiMode::Light, cx));
    });
    let (flipped_light, _) = fresh.wait(SETTLE, |d| theme(d)["mode"] == json!("light"));
    j.guard(
        "a fresh install defaults to Volt, not explicit, and paints Volt Light and Volt Dark as OS mode changes",
        fresh_ready
            && fresh_light_ok
            && flipped_dark
            && fresh_dark_ok
            && flipped_light
            && theme(&d_light)["choice"] == json!("volt")
            && theme(&d_light)["explicit"] == json!(false)
            && theme(&d_light)["resolved"] == json!("volt")
            && theme(&d_light)["surface"] == json!("#f5f6f6")
            && theme(&d_light)["accent"] == json!("#0a6888")
            && theme(&d_dark)["choice"] == json!("volt")
            && theme(&d_dark)["explicit"] == json!(false)
            && theme(&d_dark)["resolved"] == json!("volt")
            && theme(&d_dark)["surface"] == json!("#08090a")
            && theme(&d_dark)["accent"] == json!("#61d6ff"),
        json!({
            "light": {
                "choice": theme(&d_light)["choice"],
                "explicit": theme(&d_light)["explicit"],
                "resolved": theme(&d_light)["resolved"],
                "surface": theme(&d_light)["surface"],
                "accent": theme(&d_light)["accent"],
            },
            "dark": {
                "choice": theme(&d_dark)["choice"],
                "explicit": theme(&d_dark)["explicit"],
                "resolved": theme(&d_dark)["resolved"],
                "surface": theme(&d_dark)["surface"],
                "accent": theme(&d_dark)["accent"],
            },
        }),
    );

    j.step("saved pre-Volt settings move unpicked users to Volt, keep explicit System, and stay readable by older apps");
    fresh.quit();
    std::fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "appearance": {
                "theme": "system",
                "explicit": false,
                "zoom": 1,
                "text_size": "default",
                "sans_font": "geist",
                "mono_font": "jetbrains-mono",
                "terminal_font_size": 12
            },
            "toggles": { "server_stats": true, "server_auto_update": true }
        }))
        .expect("encode pre-Volt unpicked state"),
    )
    .expect("write pre-Volt unpicked state");
    let mut unpicked = Shell::open_with(&io, &sandbox, "proxy-4", None);
    let (unpicked_ready, d_unpicked) =
        unpicked.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let (unpicked_volt_ok, _) = volt_colors_report(&unpicked, "light");
    let unpicked_toggles = unpicked.nav(|n, _, _| n.toggles());
    let unpicked_sans = unpicked.nav(|n, _, _| n.appearance.sans_font.id());
    j.guard(
        "a saved pre-Volt file with explicit false moves to Volt and keeps zoom, font and toggles",
        unpicked_ready
            && unpicked_volt_ok
            && theme(&d_unpicked)["choice"] == json!("volt")
            && theme(&d_unpicked)["explicit"] == json!(false)
            && d_unpicked["zoom"]["level"] == json!(1)
            && unpicked_sans == "geist"
            && unpicked_toggles.server_stats,
        json!({
            "choice": theme(&d_unpicked)["choice"],
            "explicit": theme(&d_unpicked)["explicit"],
            "zoom": d_unpicked["zoom"]["level"],
            "sansFont": unpicked_sans,
            "serverStats": unpicked_toggles.server_stats,
        }),
    );

    unpicked.quit();
    std::fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "appearance": {
                "theme": "system",
                "explicit": true,
                "zoom": 1,
                "text_size": "default",
                "sans_font": "geist",
                "mono_font": "jetbrains-mono",
                "terminal_font_size": 12
            },
            "toggles": { "server_stats": true, "server_auto_update": true }
        }))
        .expect("encode pre-Volt explicit System state"),
    )
    .expect("write pre-Volt explicit System state");
    let mut chosen = Shell::open_with(&io, &sandbox, "proxy-5", None);
    let (chosen_ready, d_chosen) =
        chosen.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let (chosen_os_ok, _) = os_fallback_report(&chosen, "light");
    let chosen_toggles = chosen.nav(|n, _, _| n.toggles());
    let chosen_sans = chosen.nav(|n, _, _| n.appearance.sans_font.id());
    j.guard(
        "a saved pre-Volt file with explicit true stays on System and keeps zoom, font and toggles",
        chosen_ready
            && chosen_os_ok
            && theme(&d_chosen)["choice"] == json!("system")
            && theme(&d_chosen)["explicit"] == json!(true)
            && theme(&d_chosen)["resolved"] == json!("light")
            && d_chosen["zoom"]["level"] == json!(1)
            && chosen_sans == "geist"
            && chosen_toggles.server_stats,
        json!({
            "choice": theme(&d_chosen)["choice"],
            "explicit": theme(&d_chosen)["explicit"],
            "resolved": theme(&d_chosen)["resolved"],
            "zoom": d_chosen["zoom"]["level"],
            "sansFont": chosen_sans,
            "serverStats": chosen_toggles.server_stats,
        }),
    );

    chosen.nav(|n, _, cx| {
        n.set_appearance(
            |a| a.set_theme(hyprlayer_desktop::appearance::ThemeMode::Volt),
            cx,
        );
    });
    let (volt_saved, _) = chosen.wait(SETTLE, |_| {
        std::fs::read_to_string(&state_path).is_ok_and(|raw| {
            serde_json::from_str::<Value>(&raw).is_ok_and(|v| {
                v["appearance"]["theme_v2"] == json!("volt")
                    && v["appearance"]["explicit"] == json!(true)
            })
        })
    });
    let saved_raw = std::fs::read_to_string(&state_path).unwrap_or_default();
    let older_app_reads = older_app_accepts(&saved_raw);

    chosen.quit();
    std::fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "appearance": {
                "theme": "future_theme",
                "explicit": true,
                "zoom": 2,
                "sans_font": "geist"
            },
            "toggles": { "server_stats": true, "server_auto_update": false }
        }))
        .expect("encode future theme state"),
    )
    .expect("write future theme state");
    let mut unknown = Shell::open_with(&io, &sandbox, "proxy-6", None);
    let (unknown_ready, d_unknown) =
        unknown.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let unknown_toggles = unknown.nav(|n, _, _| n.toggles());
    let unknown_sans = unknown.nav(|n, _, _| n.appearance.sans_font.id());
    j.guard(
        "an explicit Volt file parses under the pre-Volt schema, and an unknown future theme keeps other settings",
        volt_saved
            && older_app_reads
            && unknown_ready
            && theme(&d_unknown)["choice"] == json!("volt")
            && d_unknown["zoom"]["level"] == json!(2)
            && unknown_sans == "geist"
            && unknown_toggles.server_stats
            && !unknown_toggles.server_auto_update,
        json!({
            "voltSaved": volt_saved,
            "olderAppReads": older_app_reads,
            "futureFallback": theme(&d_unknown)["choice"],
            "zoom": d_unknown["zoom"]["level"],
            "sansFont": unknown_sans,
            "serverStats": unknown_toggles.server_stats,
        }),
    );

    unknown.quit();

    j.step("saved v0.10/v0.11 Omarchy files move auto-assigned users to Volt and keep explicit Omarchy");
    std::fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "appearance": {
                "theme": "omarchy",
                "explicit": false,
                "zoom": 1,
                "text_size": "default",
                "sans_font": "geist",
                "mono_font": "jetbrains-mono",
                "terminal_font_size": 12
            },
            "toggles": { "server_stats": true, "server_auto_update": true }
        }))
        .expect("encode auto-assigned Omarchy state"),
    )
    .expect("write auto-assigned Omarchy state");
    let mut omarchy_auto = Shell::open_with(&io, &sandbox, "proxy-11", Some(omarchy_dir.clone()));
    let (auto_ready, d_auto) = omarchy_auto.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let auto_frames = omarchy_auto.cx.read(hyprlayer_ui::theme::frame_themes);
    let auto_all_volt = !auto_frames.is_empty()
        && auto_frames[0].frame == 1
        && auto_frames
            .iter()
            .all(|f| f.choice == "volt" && f.resolved == "volt");
    let auto_bad = frame_mismatches(&auto_frames);
    omarchy_auto.quit();

    std::fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "appearance": {
                "theme": "omarchy",
                "explicit": true,
                "zoom": 1,
                "text_size": "default",
                "sans_font": "geist",
                "mono_font": "jetbrains-mono",
                "terminal_font_size": 12
            },
            "toggles": { "server_stats": true, "server_auto_update": true }
        }))
        .expect("encode explicit Omarchy state"),
    )
    .expect("write explicit Omarchy state");
    let mut omarchy_picked = Shell::open_with(&io, &sandbox, "proxy-12", Some(omarchy_dir.clone()));
    let (picked_ready, d_picked) = omarchy_picked.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let (picked_colors_ok, _) = omarchy_colors_report(&omarchy_picked, &palette);
    let picked_frames = omarchy_picked.cx.read(hyprlayer_ui::theme::frame_themes);
    let picked_all_omarchy = !picked_frames.is_empty()
        && picked_frames[0].frame == 1
        && picked_frames
            .iter()
            .all(|f| f.choice == "omarchy" && f.resolved == "omarchy");
    let picked_bad = frame_mismatches(&picked_frames);
    omarchy_picked.quit();

    j.guard(
        "auto-assigned Omarchy moves to Volt on frame 1 while explicit Omarchy stays on Omarchy on frame 1",
        auto_ready
            && auto_all_volt
            && auto_bad.is_empty()
            && theme(&d_auto)["choice"] == json!("volt")
            && theme(&d_auto)["explicit"] == json!(false)
            && theme(&d_auto)["omarchy"] == json!("tokyo-night")
            && picked_ready
            && picked_colors_ok
            && picked_all_omarchy
            && picked_bad.is_empty()
            && theme(&d_picked)["choice"] == json!("omarchy")
            && theme(&d_picked)["explicit"] == json!(true)
            && theme(&d_picked)["resolved"] == json!("omarchy"),
        json!({
            "autoChoice": theme(&d_auto)["choice"],
            "autoExplicit": theme(&d_auto)["explicit"],
            "autoAllVolt": auto_all_volt,
            "autoBad": auto_bad,
            "pickedChoice": theme(&d_picked)["choice"],
            "pickedExplicit": theme(&d_picked)["explicit"],
            "pickedResolved": theme(&d_picked)["resolved"],
            "pickedAllOmarchy": picked_all_omarchy,
            "pickedBad": picked_bad,
        }),
    );

    j.step("Volt Auto / Light / Dark pins brightness everywhere, ignores OS flips, keeps choice across switches, and saves brightness for older apps");
    let _ = std::fs::remove_file(&state_path);
    let mut tone_shell = Shell::open_with(&io, &sandbox, "proxy-13", None);
    let (tone_ready, _) = tone_shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let tone_opened = open_settings(&mut tone_shell)
        && tone_shell.click("settings-nav:appearance")
        && tone_shell
            .wait(SETTLE, |d| painted(d, "settings:volt-tone:auto"))
            .0;
    let unpicked_before = theme(&tone_shell.dump())["explicit"] == json!(false);
    let desktop_t = tone_shell.desktop.clone();
    tone_shell.cx.update_entity(&desktop_t, |d, cx| {
        d.set_os_appearance(UiMode::Light, cx);
    });
    let _ = tone_shell.dump();
    tone_shell
        .cx
        .update(hyprlayer_ui::theme::clear_frame_themes);
    tone_shell.click("settings:volt-tone:dark");
    let (pinned_dark, d_vdark) = tone_shell.wait(SETTLE, |d| {
        theme(d)["voltTone"] == json!("dark")
            && theme(d)["mode"] == json!("dark")
            && theme(d)["surface"] == json!("#08090a")
            && theme(d)["titleBar"] == json!("#08090a")
    });
    let dark_switch_bad = frame_mismatches(&tone_shell.cx.read(hyprlayer_ui::theme::frame_themes));
    let dark_swatch = settings_page(&d_vdark)["themes"]
        .as_array()
        .and_then(|arr| arr.iter().find(|v| v["id"] == json!("volt")))
        .and_then(|v| v["swatch"][0].as_str())
        .map(str::to_string);
    let raw_dark_file = std::fs::read_to_string(&state_path).unwrap_or_default();
    let dark_json: Value = serde_json::from_str(&raw_dark_file).unwrap_or(Value::Null);
    let dark_legacy_compat = dark_json["appearance"]["theme"] == json!("dark")
        && dark_json["appearance"]["theme_v2"] == json!("volt")
        && dark_json["appearance"]["volt_tone"] == json!("dark")
        && dark_json["appearance"]["explicit"] == json!(true);

    tone_shell.click("rail-home");
    let _ = tone_shell.wait(SETTLE, |d| page(d) == "home");
    let renders_before_os_flip = tone_shell.dump()["renders"].as_u64().unwrap_or(0);
    tone_shell.cx.update_entity(&desktop_t, |d, cx| {
        d.set_os_appearance(UiMode::Dark, cx);
    });
    tone_shell.cx.update_entity(&desktop_t, |d, cx| {
        d.set_os_appearance(UiMode::Light, cx);
    });
    let d_after_os = tone_shell.dump();
    let os_flip_unchanged = theme(&d_after_os)["mode"] == json!("dark")
        && theme(&d_after_os)["surface"] == json!("#08090a")
        && d_after_os["renders"].as_u64().unwrap_or(0) <= renders_before_os_flip + 1;

    open_settings(&mut tone_shell);
    tone_shell.click("settings-nav:appearance");
    let _ = tone_shell.wait(SETTLE, |d| painted(d, "settings:theme:solarized"));
    tone_shell.click("settings:theme:solarized");
    let (hidden_on_other, _) = tone_shell.wait(SETTLE, |d| {
        theme(d)["choice"] == json!("solarized") && !painted(d, "settings:volt-tone:auto")
    });
    tone_shell.click("settings:theme:volt");
    let (kept_after_return, d_return) = tone_shell.wait(SETTLE, |d| {
        theme(d)["choice"] == json!("volt")
            && theme(d)["voltTone"] == json!("dark")
            && theme(d)["mode"] == json!("dark")
            && painted(d, "settings:volt-tone:dark")
    });
    tone_shell.click("settings:volt-tone:light");
    let (pinned_light, _) = tone_shell.wait(SETTLE, |d| {
        theme(d)["voltTone"] == json!("light")
            && theme(d)["mode"] == json!("light")
            && theme(d)["surface"] == json!("#f5f6f6")
    });
    let raw_light_file = std::fs::read_to_string(&state_path).unwrap_or_default();
    let light_json: Value = serde_json::from_str(&raw_light_file).unwrap_or(Value::Null);
    let light_legacy_compat = light_json["appearance"]["theme"] == json!("light")
        && light_json["appearance"]["theme_v2"] == json!("volt")
        && light_json["appearance"]["volt_tone"] == json!("light");
    tone_shell.quit();

    let mut reopen_dark = Shell::open_with(&io, &sandbox, "proxy-14", None);
    let (reopen_light_ready, d_reopen_light) = reopen_dark.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let reopen_light_frames = reopen_dark.cx.read(hyprlayer_ui::theme::frame_themes);
    let reopen_light_frame1 = !reopen_light_frames.is_empty()
        && reopen_light_frames[0].frame == 1
        && reopen_light_frames
            .iter()
            .all(|f| f.choice == "volt" && f.mode == "light" && f.surface == "#f5f6f6");
    let reopen_light_bad = frame_mismatches(&reopen_light_frames);
    reopen_dark.quit();

    std::fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "appearance": {
                "theme": "system",
                "theme_v2": "volt",
                "volt_tone": "neon",
                "explicit": true,
                "zoom": 1
            }
        }))
        .expect("encode unknown volt_tone state"),
    )
    .expect("write unknown volt_tone state");
    let mut bad_tone = Shell::open_with(&io, &sandbox, "proxy-15", None);
    let (bad_tone_ready, d_bad_tone) =
        bad_tone.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    bad_tone.quit();

    j.guard(
        "Volt Auto/Light/Dark switches cleanly in one frame, ignores OS flips when pinned, survives theme switches and restart, saves brightness for older apps, and defaults unknown values to Auto",
        tone_ready
            && tone_opened
            && unpicked_before
            && pinned_dark
            && dark_switch_bad.is_empty()
            && dark_swatch.as_deref() == Some("#08090a")
            && dark_legacy_compat
            && os_flip_unchanged
            && hidden_on_other
            && kept_after_return
            && theme(&d_return)["voltTone"] == json!("dark")
            && pinned_light
            && light_legacy_compat
            && reopen_light_ready
            && theme(&d_reopen_light)["voltTone"] == json!("light")
            && reopen_light_frame1
            && reopen_light_bad.is_empty()
            && bad_tone_ready
            && theme(&d_bad_tone)["voltTone"] == json!("auto")
            && d_bad_tone["zoom"]["level"] == json!(1),
        json!({
            "unpickedBefore": unpicked_before,
            "pinnedDark": pinned_dark,
            "darkSwitchBad": dark_switch_bad,
            "darkSwatch": dark_swatch,
            "darkLegacyCompat": dark_legacy_compat,
            "osFlipUnchanged": os_flip_unchanged,
            "hiddenOnOther": hidden_on_other,
            "keptAfterReturn": kept_after_return,
            "pinnedLight": pinned_light,
            "lightLegacyCompat": light_legacy_compat,
            "reopenLightFrame1": reopen_light_frame1,
            "reopenLightBad": reopen_light_bad,
            "unknownReadsAsAuto": theme(&d_bad_tone)["voltTone"],
        }),
    );

    j.step("Critters: Match theme picks Ring in Volt and Classic elsewhere, explicit Ring persists, and files stay forward and backward compatible");
    let _ = std::fs::remove_file(&state_path);
    let mut critter_shell = Shell::open_with(&io, &sandbox, "proxy-16", Some(omarchy_dir.clone()));
    let (critter_ready, d_init) = critter_shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let volt_default_ring = d_init["critters"]["choice"] == json!("match-theme")
        && d_init["critters"]["set"] == json!("ring");
    let desktop_c = critter_shell.desktop.clone();
    critter_shell.cx.update_entity(&desktop_c, |d, cx| {
        d.set_os_appearance(UiMode::Dark, cx);
    });
    let (_, d_vdark_ring) = critter_shell.wait(SETTLE, |d| theme(d)["mode"] == json!("dark"));
    let volt_dark_ring = d_vdark_ring["critters"]["set"] == json!("ring");
    critter_shell.cx.update_entity(&desktop_c, |d, cx| {
        d.set_os_appearance(UiMode::Light, cx);
    });
    let (_, d_vlight_ring) = critter_shell.wait(SETTLE, |d| theme(d)["mode"] == json!("light"));
    let volt_light_ring = d_vlight_ring["critters"]["set"] == json!("ring");

    let critter_opened = open_settings(&mut critter_shell)
        && critter_shell.click("settings-nav:appearance")
        && critter_shell
            .wait(SETTLE, |d| {
                painted(d, "settings:critters:match-theme")
                    && painted(d, "settings:critters:classic")
                    && painted(d, "settings:critters:sci-fi")
                    && painted(d, "settings:critters:ring")
            })
            .0;

    critter_shell.click("settings:theme:dark");
    let (dark_classic, _) = critter_shell.wait(SETTLE, |d| {
        theme(d)["choice"] == json!("dark") && d["critters"]["set"] == json!("classic")
    });
    critter_shell.click("settings:theme:omarchy");
    let (omarchy_classic, _) = critter_shell.wait(SETTLE, |d| {
        theme(d)["choice"] == json!("omarchy") && d["critters"]["set"] == json!("classic")
    });

    critter_shell.click("settings:critters:sci-fi");
    let (scifi_picked, _) = critter_shell.wait(SETTLE, |d| {
        d["critters"]["choice"] == json!("sci-fi") && d["critters"]["set"] == json!("sci-fi")
    });
    critter_shell.click("settings:critters:classic");
    let (classic_picked, _) = critter_shell.wait(SETTLE, |d| {
        d["critters"]["choice"] == json!("classic") && d["critters"]["set"] == json!("classic")
    });
    critter_shell.click("settings:critters:ring");
    let (ring_picked, _) = critter_shell.wait(SETTLE, |d| {
        d["critters"]["choice"] == json!("ring") && d["critters"]["set"] == json!("ring")
    });
    critter_shell.chord("view.zoomIn");
    let _ = critter_shell.wait(SETTLE, |d| d["zoom"]["level"] == json!(1));
    let (ring_saved, _) = critter_shell.wait(SETTLE, |_| {
        std::fs::read_to_string(&state_path).is_ok_and(|raw| {
            serde_json::from_str::<Value>(&raw)
                .is_ok_and(|v| v["appearance"]["critters"] == json!("ring"))
        })
    });
    let ring_raw = std::fs::read_to_string(&state_path).unwrap_or_default();
    let ring_json: Value = serde_json::from_str(&ring_raw).unwrap_or(Value::Null);
    let ring_older_ok = ring_json["appearance"]["theme"] == json!("omarchy")
        && ring_json["appearance"]["critters"] == json!("ring");
    critter_shell.quit();

    let mut critter_reopen = Shell::open_with(&io, &sandbox, "proxy-17", Some(omarchy_dir.clone()));
    let (reopen_ring_ready, d_reopen_ring) = critter_reopen.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let reopen_ring_ok = d_reopen_ring["critters"]["choice"] == json!("ring")
        && d_reopen_ring["critters"]["set"] == json!("ring")
        && theme(&d_reopen_ring)["choice"] == json!("omarchy");
    critter_reopen.quit();

    std::fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "appearance": {
                "theme": "system",
                "theme_v2": "volt",
                "critters": "future-style",
                "explicit": true,
                "zoom": 2,
                "sans_font": "geist"
            },
            "toggles": { "server_stats": true }
        }))
        .expect("encode unknown critter choice"),
    )
    .expect("write unknown critter choice");
    let mut critter_unknown = Shell::open_with(&io, &sandbox, "proxy-18", None);
    let (unknown_critter_ready, d_unknown_critter) = critter_unknown.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let unknown_sans = critter_unknown.nav(|n, _, _| n.appearance.sans_font.id());
    let unknown_critter_ok = d_unknown_critter["critters"]["choice"] == json!("match-theme")
        && d_unknown_critter["critters"]["set"] == json!("ring")
        && d_unknown_critter["zoom"]["level"] == json!(2)
        && unknown_sans == "geist";
    critter_unknown.quit();

    j.guard(
        "Match theme picks Ring in Volt (dark and light) and Classic in other themes and Omarchy; explicit choices work, Ring persists, and unknown values fall back cleanly",
        critter_ready
            && volt_default_ring
            && volt_dark_ring
            && volt_light_ring
            && critter_opened
            && dark_classic
            && omarchy_classic
            && scifi_picked
            && classic_picked
            && ring_picked
            && ring_saved
            && ring_older_ok
            && reopen_ring_ready
            && reopen_ring_ok
            && unknown_critter_ready
            && unknown_critter_ok,
        json!({
            "voltDefaultRing": volt_default_ring,
            "voltDarkRing": volt_dark_ring,
            "voltLightRing": volt_light_ring,
            "darkClassic": dark_classic,
            "omarchyClassic": omarchy_classic,
            "scifiPicked": scifi_picked,
            "classicPicked": classic_picked,
            "ringPicked": ring_picked,
            "ringSaved": ring_saved,
            "ringOlderOk": ring_older_ok,
            "reopenRingOk": reopen_ring_ok,
            "unknownCritterOk": unknown_critter_ok,
        }),
    );

    frame_theme_consistency(&mut j, &io, &sandbox, &client, &project);
    j.finish();
}

fn frame_mismatches(frames: &[hyprlayer_ui::theme::FrameTheme]) -> Vec<Value> {
    let mut bad = Vec::new();
    for f in frames {
        let mut issues = Vec::new();
        if f.component_bg != f.surface {
            issues.push(format!(
                "component_bg={} != surface={}",
                f.component_bg, f.surface
            ));
        }
        if f.component_fg != f.ink {
            issues.push(format!("component_fg={} != ink={}", f.component_fg, f.ink));
        }
        if f.component_primary != f.accent {
            issues.push(format!(
                "component_primary={} != accent={}",
                f.component_primary, f.accent
            ));
        }
        if f.highlight_keyword.as_deref() != Some(f.accent.as_str()) {
            issues.push(format!(
                "highlight_keyword={:?} != accent={}",
                f.highlight_keyword, f.accent
            ));
        }
        if f.terminal_bg != f.surface {
            issues.push(format!(
                "terminal_bg={} != surface={}",
                f.terminal_bg, f.surface
            ));
        }
        if let Some(bg) = &f.painted_graph_backdrop_surface
            && bg != &f.surface
        {
            issues.push(format!(
                "graph_backdrop_surface={bg} != surface={}",
                f.surface
            ));
        }
        if let Some(art_ink) = &f.painted_first_run_art_ink
            && art_ink != &f.ink
        {
            issues.push(format!(
                "first_run_art_ink={art_ink} != ink={} (surface={})",
                f.ink, f.surface
            ));
        }
        if let Some(tbg) = &f.painted_terminal_bg
            && tbg != &f.surface
        {
            issues.push(format!(
                "painted_terminal_bg={tbg} != surface={}",
                f.surface
            ));
        }
        if let Some(tfg) = &f.painted_terminal_fg
            && tfg != &f.terminal_fg
        {
            issues.push(format!(
                "painted_terminal_fg={tfg} != terminal_fg={}",
                f.terminal_fg
            ));
        }
        if let Some(dink) = &f.painted_diff_ink
            && dink != &f.ink
        {
            issues.push(format!("painted_diff_ink={dink} != ink={}", f.ink));
        }
        if let Some(dkw) = &f.painted_diff_keyword
            && dkw != &f.accent
        {
            issues.push(format!("painted_diff_keyword={dkw} != accent={}", f.accent));
        }
        if !issues.is_empty() {
            bad.push(json!({
                "frame": f.frame,
                "choice": f.choice,
                "mode": f.mode,
                "surface": f.surface,
                "issues": issues,
            }));
        }
    }
    bad
}

fn frame_theme_consistency(
    j: &mut Journey,
    io: &Io,
    sandbox: &Sandbox,
    client: &RpcClient,
    project: &str,
) {
    use hyprlayer_desktop::appearance::ThemeMode;
    use hyprlayer_desktop::features::review::{Goto, request_open_at};
    use hyprlayer_desktop::features::terminal::Kind;
    use hyprlayer_e2e::flows::create_workstream;
    use hyprlayer_ui::theme::{clear_frame_themes, frame_themes};

    let state_path = sandbox.root.join("desktop/config/native-client-state.json");
    let _ = std::fs::remove_file(&state_path);

    j.step("launch paints Volt on frame 1 before and after server settings arrive");
    let mut fresh = Shell::open_with(io, sandbox, "proxy-7", None);
    let (fresh_ready, _) = fresh.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let initial_os = fresh.cx.read(ui_mode);
    let initial_volt_surface = rgb_hex(Tokens::volt(initial_os).surface);
    let flipped_os = match initial_os {
        UiMode::Dark => UiMode::Light,
        UiMode::Light => UiMode::Dark,
    };
    let flipped_volt_surface = rgb_hex(Tokens::volt(flipped_os).surface);
    let fresh_frames = fresh.cx.read(frame_themes);
    let fresh_frame1_ok = fresh_frames.first().is_some_and(|f| {
        f.frame == 1
            && f.choice == "volt"
            && f.resolved == "volt"
            && f.surface == initial_volt_surface
            && f.component_bg == initial_volt_surface
    });
    let fresh_saw_pre_bootstrap = fresh_frames.iter().any(|f| !f.has_bootstrap);
    let fresh_saw_post_bootstrap = fresh_frames.iter().any(|f| f.has_bootstrap);
    let fresh_all_volt = fresh_frames
        .iter()
        .all(|f| f.choice == "volt" && f.resolved == "volt" && f.surface == initial_volt_surface);
    let fresh_bad = frame_mismatches(&fresh_frames);
    fresh.quit();

    std::fs::write(
        &state_path,
        r#"{"appearance":{"theme":"system","explicit":false}}"#,
    )
    .expect("write pre-Volt unpicked state");
    let mut upgraded = Shell::open_with(io, sandbox, "proxy-8", None);
    let (upg_ready, _) = upgraded.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let upg_frames = upgraded.cx.read(frame_themes);
    let upg_all_volt = !upg_frames.is_empty()
        && upg_frames[0].frame == 1
        && upg_frames.iter().all(|f| {
            f.choice == "volt" && f.resolved == "volt" && f.surface == initial_volt_surface
        });
    let upg_bad = frame_mismatches(&upg_frames);
    upgraded.quit();

    std::fs::write(
        &state_path,
        r#"{"appearance":{"theme":"solarized","explicit":true}}"#,
    )
    .expect("write explicit Solarized state");
    let mut solarized = Shell::open_with(io, sandbox, "proxy-9", None);
    let (sol_ready, _) = solarized.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let sol_frames = solarized.cx.read(frame_themes);
    let sol_all_solarized = !sol_frames.is_empty()
        && sol_frames[0].frame == 1
        && sol_frames.iter().all(|f| {
            f.choice == "solarized" && f.resolved == "solarized" && f.surface == "#002b36"
        });
    let sol_bad = frame_mismatches(&sol_frames);
    solarized.quit();

    j.guard(
        "frame 1 matches the right theme on fresh install, pre-Volt upgrade and explicit theme",
        fresh_ready
            && fresh_frame1_ok
            && fresh_saw_post_bootstrap
            && fresh_all_volt
            && fresh_bad.is_empty()
            && upg_ready
            && upg_all_volt
            && upg_bad.is_empty()
            && sol_ready
            && sol_all_solarized
            && sol_bad.is_empty(),
        json!({
            "freshFrame1Ok": fresh_frame1_ok,
            "freshSawPreBootstrap": fresh_saw_pre_bootstrap,
            "freshSawPostBootstrap": fresh_saw_post_bootstrap,
            "freshAllVolt": fresh_all_volt,
            "freshBad": fresh_bad,
            "upgradeAllVolt": upg_all_volt,
            "upgradeBad": upg_bad,
            "solarizedAllSolarized": sol_all_solarized,
            "solarizedBad": sol_bad,
        }),
    );

    j.step("theme and OS changes repaint dashboard, terminal and diff in the same frame");
    let _ = std::fs::remove_file(&state_path);
    let mut shell = Shell::open_with(io, sandbox, "proxy-10", None);
    let (ready, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    let graph_backdrop_ready = until(&mut shell, |shell| {
        shell.cx.read(frame_themes).iter().any(|f| {
            f.painted_graph_backdrop_surface.as_deref() == Some(initial_volt_surface.as_str())
        })
    });
    shell.cx.update(clear_frame_themes);
    let desktop = shell.desktop.clone();
    shell.cx.update_entity(&desktop, |d, cx| {
        d.set_os_appearance(flipped_os, cx);
    });
    let _ = shell.dump();
    let volt_os_switch_frames = shell.cx.read(frame_themes);
    let volt_os_bad = frame_mismatches(&volt_os_switch_frames);
    let volt_os_switched_immediate = volt_os_switch_frames
        .first()
        .is_some_and(|f| f.surface == flipped_volt_surface);

    shell.nav(|n, _, cx| n.set_appearance(|a| a.set_theme(ThemeMode::Dark), cx));
    let dark_backdrop_ready = until(&mut shell, |shell| {
        shell
            .cx
            .read(frame_themes)
            .iter()
            .any(|f| f.painted_graph_backdrop_surface.as_deref() == Some("#111113"))
    });
    shell.cx.update(clear_frame_themes);
    shell.nav(|n, _, cx| n.set_appearance(|a| a.set_theme(ThemeMode::Light), cx));
    let _ = shell.dump();
    let other_switch_frames = shell.cx.read(frame_themes);
    let other_bad = frame_mismatches(&other_switch_frames);
    let other_switched_immediate = other_switch_frames
        .first()
        .is_some_and(|f| f.choice == "light" && f.surface == "#f7f7f7");

    let empty_sandbox = Sandbox::new();
    let empty_server = io.handle().block_on(Server::start(&empty_sandbox));
    let mut first_run = Shell::open_with(io, &empty_sandbox, "proxy-fr", None);
    let _ = first_run.wait(Duration::from_secs(10), |d| painted(d, "firstrun-page-art"));
    let fr_art_ready = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            first_run.dump();
            if first_run
                .cx
                .read(frame_themes)
                .iter()
                .any(|f| f.painted_first_run_art_ink.is_some())
            {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            first_run.wait(Duration::from_millis(100), |_| false);
        }
    };
    first_run.cx.update(clear_frame_themes);
    let fr_desktop = first_run.desktop.clone();
    first_run.cx.update_entity(&fr_desktop, |d, cx| {
        d.set_os_appearance(flipped_os, cx);
    });
    let _ = first_run.dump();
    let fr_frames = first_run.cx.read(frame_themes);
    let fr_bad = frame_mismatches(&fr_frames);
    first_run.quit();
    drop(empty_server);

    shell.nav(|n, _, cx| n.set_appearance(|a| a.set_theme(ThemeMode::Volt), cx));
    shell.cx.update_entity(&desktop, |d, cx| {
        d.set_os_appearance(UiMode::Dark, cx);
    });
    let ws = io.handle().block_on(create_workstream(
        j,
        client,
        project,
        "Same-frame theme switch",
    ));
    let ws_id = hyprlayer_e2e::text(&ws, "/item/id");
    let wt_path = hyprlayer_e2e::text(&ws, "/item/worktreePath");
    std::fs::write(
        Path::new(&wt_path).join("README.md"),
        "# demo\n\nupdated in volt\n",
    )
    .expect("edit README in worktree");
    shell.wait(SETTLE, |d| {
        d["lists"]["workstreams"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|r| r["key"].as_str() == Some(ws_id.as_str()))
        })
    });
    shell.nav(|n, _, cx| {
        let _ = n.open_terminal(
            &ws_id,
            Kind::Shell {
                workstream: ws_id.clone(),
            },
            cx,
        );
    });
    let term_painted = until(&mut shell, |shell| {
        shell
            .cx
            .read(frame_themes)
            .iter()
            .any(|f| f.painted_terminal_bg.as_deref() == Some("#08090a"))
    });
    shell.cx.update(clear_frame_themes);
    shell.cx.update_entity(&desktop, |d, cx| {
        d.set_os_appearance(UiMode::Light, cx);
    });
    let _ = shell.dump();
    shell.nav(|n, _, cx| n.set_appearance(|a| a.set_theme(ThemeMode::Solarized), cx));
    let _ = shell.dump();
    let term_frames = shell.cx.read(frame_themes);
    let term_bad = frame_mismatches(&term_frames);
    let term_saw_volt_light = term_frames
        .iter()
        .any(|f| f.painted_terminal_bg.as_deref() == Some("#f5f6f6"));
    let term_saw_solarized = term_frames
        .iter()
        .any(|f| f.painted_terminal_bg.as_deref() == Some("#002b36"));

    shell.nav(|n, _, cx| {
        n.set_appearance(|a| a.set_theme(ThemeMode::Volt), cx);
        if let Some(w) = n.workstream(&ws_id, cx) {
            request_open_at(
                &w.item,
                Goto {
                    file: Some("README.md".into()),
                    ..Goto::default()
                },
                cx,
            );
        }
    });
    let diff_painted = until(&mut shell, |shell| {
        shell
            .cx
            .read(frame_themes)
            .iter()
            .any(|f| f.painted_diff_keyword.is_some())
    });
    shell.cx.update(clear_frame_themes);
    shell.cx.update_entity(&desktop, |d, cx| {
        d.set_os_appearance(UiMode::Dark, cx);
    });
    let _ = shell.dump();
    shell.nav(|n, _, cx| n.set_appearance(|a| a.set_theme(ThemeMode::Claude), cx));
    let _ = shell.dump();
    let diff_frames = shell.cx.read(frame_themes);
    let diff_bad = frame_mismatches(&diff_frames);
    let diff_saw_volt_dark = diff_frames
        .iter()
        .any(|f| f.painted_diff_keyword.as_deref() == Some("#61d6ff"));
    let diff_saw_claude = diff_frames
        .iter()
        .any(|f| f.painted_diff_keyword.as_deref() == Some("#d97757"));

    shell.nav(|n, _, cx| {
        n.set_appearance(
            |a| {
                a.set_theme(ThemeMode::Volt);
                a.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Auto);
            },
            cx,
        );
    });
    shell.cx.update_entity(&desktop, |d, cx| {
        d.set_os_appearance(UiMode::Dark, cx);
    });
    shell.click("rail-home");
    let _ = shell.wait(SETTLE, |d| page(d) == "home");
    shell.cx.update(clear_frame_themes);
    shell.nav(|n, _, cx| n.go(hyprlayer_desktop::navigation::Route::project(project), cx));
    let (nav_board, _) = shell.wait(SETTLE, |d| page(d) == "board");
    shell.nav(|n, _, cx| n.open_workstream(&ws_id, cx));
    let (nav_ws, _) = shell.wait(SETTLE, |d| page(d) == "workstream");
    open_settings(&mut shell);
    let (nav_settings, _) = shell.wait(SETTLE, |d| page(d) == "settings");
    shell.click("rail-home");
    let (nav_home, _) = shell.wait(SETTLE, |d| page(d) == "home");
    let nav_frames = shell.cx.read(frame_themes);
    let nav_bad = frame_mismatches(&nav_frames);
    let nav_steady_volt = !nav_frames.is_empty()
        && nav_frames
            .iter()
            .all(|f| f.choice == "volt" && f.surface == "#08090a");

    shell.cx.update(clear_frame_themes);
    for tone in [
        hyprlayer_desktop::appearance::VoltTone::Light,
        hyprlayer_desktop::appearance::VoltTone::Dark,
        hyprlayer_desktop::appearance::VoltTone::Auto,
    ] {
        shell.nav(|n, _, cx| n.set_appearance(|a| a.set_volt_tone(tone), cx));
        let _ = shell.dump();
    }
    let tone_frames = shell.cx.read(frame_themes);
    let tone_bad = frame_mismatches(&tone_frames);
    let tone_saw_both = tone_frames.iter().any(|f| f.surface == "#f5f6f6")
        && tone_frames.iter().any(|f| f.surface == "#08090a");

    j.guard(
        "switching theme or OS appearance updates every painted surface in the same frame",
        ready
            && graph_backdrop_ready
            && volt_os_switched_immediate
            && volt_os_bad.is_empty()
            && dark_backdrop_ready
            && other_switched_immediate
            && other_bad.is_empty()
            && fr_art_ready
            && fr_bad.is_empty()
            && term_painted
            && term_saw_volt_light
            && term_saw_solarized
            && term_bad.is_empty()
            && diff_painted
            && diff_saw_volt_dark
            && diff_saw_claude
            && diff_bad.is_empty()
            && nav_board
            && nav_ws
            && nav_settings
            && nav_home
            && nav_steady_volt
            && nav_bad.is_empty()
            && tone_saw_both
            && tone_bad.is_empty(),
        json!({
            "graphBackdropReady": graph_backdrop_ready,
            "voltOsSwitchedImmediate": volt_os_switched_immediate,
            "voltOsBad": volt_os_bad,
            "darkBackdropReady": dark_backdrop_ready,
            "otherSwitchedImmediate": other_switched_immediate,
            "otherBad": other_bad,
            "firstRunArtReady": fr_art_ready,
            "firstRunBad": fr_bad,
            "terminalPainted": term_painted,
            "terminalSawVoltLight": term_saw_volt_light,
            "terminalSawSolarized": term_saw_solarized,
            "terminalBad": term_bad,
            "diffPainted": diff_painted,
            "diffSawVoltDark": diff_saw_volt_dark,
            "diffSawClaude": diff_saw_claude,
            "diffBad": diff_bad,
            "navSteadyVolt": nav_steady_volt,
            "navBad": nav_bad,
            "toneSawBoth": tone_saw_both,
            "toneBad": tone_bad,
        }),
    );

    shell.quit();
}

fn older_app_accepts(raw: &str) -> bool {
    const LEGACY_THEMES: [&str; 8] = [
        "system",
        "omarchy",
        "light",
        "claude",
        "dark",
        "solarized",
        "cobalt",
        "matrix",
    ];
    serde_json::from_str::<Value>(raw).is_ok_and(|v| {
        v["appearance"]["theme"]
            .as_str()
            .is_some_and(|t| LEGACY_THEMES.contains(&t))
            && v["appearance"]["explicit"] == json!(true)
            && v["appearance"]["zoom"] == json!(1)
            && v["toggles"]["server_stats"] == json!(true)
    })
}

#[cfg(feature = "render-capture")]
mod volt_capture {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use gpui::{
        AppContext as _, Entity, HeadlessAppContext, Modifiers, MouseButton, MouseMoveEvent,
        PlatformInput, WindowHandle, point, px, size,
    };
    use gpui_component::Root;
    use hyprlayer_client::hosts::Target;
    use hyprlayer_client::paths::AppPaths;
    use hyprlayer_core::models::{
        MergeEntry, MergeEntryState, MergeLine, MergeLineState, MergeMethod, MergePlaces,
        ReviewSide,
    };
    use hyprlayer_core::runtime::library::CreateDocumentRequest;
    use hyprlayer_core::runtime::reviews::AddReviewCommentRequest;
    use hyprlayer_core::{Harness, Stage};
    use hyprlayer_desktop::appearance::ThemeMode;
    use hyprlayer_desktop::config::Config;
    use hyprlayer_desktop::desktop::Desktop;
    use hyprlayer_desktop::drive;
    use hyprlayer_desktop::features::review::{Goto, request_open_at};
    use hyprlayer_desktop::features::terminal::Kind;
    use hyprlayer_desktop::io::Io;
    use hyprlayer_desktop::navigation::Route;
    use hyprlayer_desktop::shell;
    use hyprlayer_desktop::state::merge_line::TestMergeState;
    use hyprlayer_desktop::tabs::tree::{SESSION, TabSpec};
    use hyprlayer_e2e::desktop::{painted, settle};
    use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
    use hyprlayer_e2e::proxy::Proxy;
    use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, keystrokes, text};
    use hyprlayer_server::streams::StreamStartOpts;
    use hyprlayer_ui::theme::{Mode, Tokens};

    use super::SETTLE;

    fn headless_text_system() -> std::sync::Arc<dyn gpui::PlatformTextSystem> {
        #[cfg(target_os = "macos")]
        {
            std::sync::Arc::new(gpui_apple::AppleTextSystem::new())
        }
        #[cfg(not(target_os = "macos"))]
        {
            gpui_platform::current_platform(true).text_system()
        }
    }

    fn save_png(image: &image::RgbaImage, path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create screenshot dir");
        }
        image.save(path).expect("save screenshot png");
    }

    struct CaptureShell {
        cx: HeadlessAppContext,
        window: WindowHandle<Root>,
        desktop: Entity<Desktop>,
        _proxy: Proxy,
    }

    impl CaptureShell {
        fn open(io: &Io, sandbox: &Sandbox, name: &str, setup_gate: bool) -> Self {
            let proxy_dir = sandbox.root.join(format!("cap-proxy-{name}"));
            let proxy = Proxy::start(io.handle(), &proxy_dir, sandbox.socket());
            let dir = sandbox.root.join(format!("cap-desktop-{name}"));
            let paths = AppPaths {
                config: dir.join("config"),
                data: dir.join("data"),
                log: dir.join("logs"),
            };
            let base = Config::new(
                "ai.brightblock.hyprlayer.e2e".into(),
                paths,
                Some(Target::LocalProfile(proxy_dir)),
            )
            .expect("prepare capture profile");
            let config = if setup_gate {
                Config {
                    setup_gate: true,
                    ..base
                }
            } else {
                settle(base)
            };
            let mut cx = HeadlessAppContext::with_platform(
                headless_text_system(),
                std::sync::Arc::new(hyprlayer_ui::art::Assets),
                gpui_platform::current_headless_renderer,
            );
            cx.allow_parking();
            cx.update(shell::init);
            let mut desktop = None;
            let io = io.clone();
            let window = cx
                .open_window(size(px(1440.0), px(900.0)), |window, cx| {
                    let view = cx.new(|cx| Desktop::new(config, io, window, cx));
                    desktop = Some(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open headless window");
            cx.simulate_window_scale_factor_change(window.into(), 2.0);
            cx.run_until_parked();
            Self {
                cx,
                window,
                desktop: desktop.expect("desktop root"),
                _proxy: proxy,
            }
        }

        fn dump(&mut self) -> Value {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
            self.cx.run_until_parked();
            let desktop = self.desktop.clone();
            self.cx.read_entity(&desktop, |d, cx| d.dump(cx))
        }

        fn wait(&mut self, within: Duration, done: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + within;
            loop {
                let d = self.dump();
                if done(&d) {
                    return d;
                }
                if Instant::now() >= deadline {
                    let chips: Vec<&str> = d["painted"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str())
                        .filter(|s| s.starts_with("sidebar-chip:"))
                        .collect();
                    panic!("capture wait timed out; sidebar chips={chips:?}");
                }
                std::thread::sleep(Duration::from_millis(50));
                self.cx.advance_clock(Duration::from_millis(50));
            }
        }

        fn click(&mut self, id: &str) {
            self.dump();
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                drive::press_id(window, id, MouseButton::Left, cx)
            });
            self.cx.run_until_parked();
        }

        fn park_mouse(&mut self) {
            let _ = self.cx.update_window(self.window.into(), |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(720.0), px(450.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
            });
            self.cx.run_until_parked();
        }

        fn set_volt(&mut self, os: Mode) {
            let desktop = self.desktop.clone();
            let nav = self.cx.read_entity(&desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(
                    |a| {
                        a.set_theme(ThemeMode::Volt);
                        a.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Auto);
                    },
                    cx,
                );
            });
            self.cx.update_entity(&desktop, |d, cx| {
                d.set_os_appearance(os, cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn set_volt_tone(&mut self, tone: hyprlayer_desktop::appearance::VoltTone, os: Mode) {
            let desktop = self.desktop.clone();
            let nav = self.cx.read_entity(&desktop, |d, _| d.navigation.clone());
            self.cx.update_entity(&desktop, |d, cx| {
                d.set_os_appearance(os, cx);
            });
            self.cx.update_entity(&nav, |n, cx| {
                n.set_appearance(
                    |a| {
                        a.set_theme(ThemeMode::Volt);
                        a.set_volt_tone(tone);
                    },
                    cx,
                );
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn set_pre_fix_status_volt(&mut self, os: Mode) {
            self.set_volt(os);
            let mut t = Tokens::volt(os);
            let v4 = Tokens::for_mode(os);
            t.info = v4.info;
            t.brand = v4.brand;
            t.brand_soft = v4.brand_soft;
            let desktop = self.desktop.clone();
            self.cx.update_entity(&desktop, |d, cx| {
                d.install_tokens_for_capture(os, t, cx);
            });
            self.cx.run_until_parked();
            self.dump();
        }

        fn save(&mut self, path: &Path) {
            self.cx.advance_clock(Duration::from_millis(150));
            self.dump();
            let image = self
                .cx
                .capture_screenshot(self.window.into())
                .expect("render offscreen screenshot");
            save_png(&image, path);
        }

        fn save_volt_pair(&mut self, out: &Path, name: &str) {
            self.set_volt(Mode::Dark);
            self.save(&out.join("dark").join(format!("{name}.png")));
            self.set_volt(Mode::Light);
            self.save(&out.join("light").join(format!("{name}.png")));
        }

        fn save_critters_today(&mut self, out: &Path, name: &str) {
            for (os, tag) in [(Mode::Dark, "dark"), (Mode::Light, "light")] {
                self.set_volt(os);
                let mut t = Tokens::volt(os);
                t.critters = Tokens::for_mode(os).critters;
                let desktop = self.desktop.clone();
                self.cx.update_entity(&desktop, |d, cx| {
                    d.install_tokens_for_capture(os, t, cx);
                });
                self.cx.run_until_parked();
                self.dump();
                self.save(&out.join("critters").join(format!("{name}-today-{tag}.png")));
            }
        }

        fn save_critters_volt(&mut self, out: &Path, name: &str) {
            for (os, tag) in [(Mode::Dark, "dark"), (Mode::Light, "light")] {
                self.set_volt(os);
                self.save(&out.join("critters").join(format!("{name}-volt-{tag}.png")));
            }
        }

        fn save_status_before(&mut self, out: &Path, name: &str) {
            self.set_pre_fix_status_volt(Mode::Dark);
            self.save(&out.join("status").join(format!("{name}-before-dark.png")));
            self.set_pre_fix_status_volt(Mode::Light);
            self.save(&out.join("status").join(format!("{name}-before-light.png")));
        }
    }

    const THEME_BASE: &str = r#"pub fn resolve_mode(dark: bool) -> &'static str {
    if dark {
        "dark"
    } else {
        "light"
    }
}

pub fn accent_color(dark: bool) -> u32 {
    let base = 0xececee;
    if dark { base } else { 0x111111 }
}

pub struct Palette {
    pub surface: u32,
    pub accent: u32,
}
"#;

    const THEME_EDIT: &str = r#"pub fn resolve_mode(dark: bool) -> &'static str {
    match dark {
        true => "volt-dark",
        false => "volt-light",
    }
}

pub fn accent_color(dark: bool) -> u32 {
    match dark {
        true => 0x61d6ff,
        false => 0x0a6888,
    }
}

pub struct Palette {
    pub surface: u32,
    pub accent: u32,
    pub info: u32,
}
"#;

    const CAPTURE_CLAUDE: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then
  echo '2.1.322 (Claude Code)'
  exit 0
fi
sid=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id) sid="$2"; shift 2 ;;
    *) shift ;;
  esac
done
turn=0
while IFS= read -r line; do
  case "$line" in
    *control_response*|*'"subtype":"initialize"'*) continue ;;
  esac
  turn=$((turn + 1))
  [ "$turn" = 1 ] && printf '{"type":"system","subtype":"init","session_id":"%s","model":"claude-opus-4-6","tools":[]}\n' "$sid"
  case "$line" in
    *ASK_PERMISSION*)
      printf '{"type":"control_request","request_id":"req-%s","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"cargo xtask lint"}}}\n' "$turn"
      IFS= read -r _ || break
      ;;
    *STAY_WORKING*)
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Working through the palette verification..."}]},"session_id":"%s"}\n' "$sid"
      sleep 300
      ;;
    *FAIL_TURN*)
      exit 1
      ;;
  esac
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Volt dark and light palettes are verified across all contrast pairs. Review and brand are cleanly separated from the cyan accent, and legacy unpicked profiles migrate to Volt while explicit System choices stay untouched."}]},"session_id":"%s"}\n' "$sid"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"%s","num_turns":%s,"total_cost_usd":0.01,"usage":{"input_tokens":420,"output_tokens":64,"cache_read_input_tokens":0,"cache_creation_input_tokens":0},"modelUsage":{"claude-opus-4-6":{"contextWindow":200000}}}\n' "$sid" "$turn"
done
"#;

    pub fn run(io: &Io) {
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/design/volt");
        let sandbox = Sandbox::new();
        sandbox.stage_tool("claude", CAPTURE_CLAUDE);
        let mut j = Journey::new("volt_capture", &sandbox);
        let repo = sandbox.fixture_repo(
            "hyprlayer",
            &[
                ("README.md", "# Hyprlayer\n\nDesktop orchestrator.\n"),
                ("src/theme.rs", THEME_BASE),
            ],
        );
        let server = io.handle().block_on(Server::start(&sandbox));
        let client = server.client();

        let mut setup_shell = CaptureShell::open(io, &sandbox, "setup", true);
        setup_shell.wait(SETTLE, |d| {
            d["setup"]["step"] == json!(1)
                && d["setup"]["state"]["loading"] == json!(false)
                && d["setup"]["state"]["linking"] == json!(false)
        });
        setup_shell.save_volt_pair(&out, "09-setup");
        setup_shell.click("setup-next");
        setup_shell.wait(SETTLE, |d| {
            d["setup"]["step"] == json!(2) && painted(d, "setup-lead:claude")
        });
        setup_shell.save_volt_pair(&out, "09b-setup-lead");
        setup_shell.click("setup-next");
        setup_shell.wait(SETTLE, |d| {
            d["setup"]["step"] == json!(3) && painted(d, "setup-mode:create")
        });
        setup_shell.save_volt_pair(&out, "09c-setup-thoughts");
        drop(setup_shell);

        let project = io
            .handle()
            .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

        let ws_plan = io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project,
            "Audit contrast across status tokens",
        ));
        let ws_impl = io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project,
            "Add Volt dark and light palettes",
        ));
        let ws_wait = io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project,
            "Migrate unpicked users to Volt",
        ));
        let ws_review = io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project,
            "Separate review and info hues",
        ));
        let ws_merged = io.handle().block_on(create_workstream(
            &mut j,
            &client,
            &project,
            "Fix terminal restart race",
        ));

        let id_plan = text(&ws_plan, "/item/id");
        let id_impl = text(&ws_impl, "/item/id");
        let id_wait = text(&ws_wait, "/item/id");
        let id_review = text(&ws_review, "/item/id");
        let id_merged = text(&ws_merged, "/item/id");
        let branch_impl = text(&ws_impl, "/item/branch");

        let extra_titles = [
            "Tune diff highlight contrast",
            "Polish setup choice cards",
            "Verify zero-flash launch",
            "Sync quick settings picker",
            "Update left rail active bar",
            "Refine sidebar critter hues",
            "Check Omarchy fallback",
        ];
        let mut extra_ids = Vec::new();
        for title in extra_titles {
            let ws = io
                .handle()
                .block_on(create_workstream(&mut j, &client, &project, title));
            extra_ids.push(text(&ws, "/item/id"));
        }
        let id_working = extra_ids[0].clone();
        let id_failed = extra_ids[1].clone();

        let wt_review = PathBuf::from(text(&ws_review, "/item/worktreePath"));
        std::fs::write(wt_review.join("src/theme.rs"), THEME_EDIT).expect("write diff edit");

        let s_wait_id = io.handle().block_on(async {
            let (s_working, _, _, _) = client
                .start_stage_session_stream(
                    id_working.clone(),
                    Stage::Implement,
                    "STAY_WORKING Check all eight critter colors".into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        ..StreamStartOpts::default()
                    },
                )
                .await
                .expect("start working session");
            let _ = client.launch_and_converse(s_working.id.clone()).await;

            let (s_impl, _, _, _) = client
                .start_stage_session_stream(
                    id_impl.clone(),
                    Stage::Implement,
                    "Add Volt tokens and terminal palette".into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        ..StreamStartOpts::default()
                    },
                )
                .await
                .expect("start impl session");
            let _ = client.launch_and_converse(s_impl.id.clone()).await;

            let (s_wait, _, _, _) = client
                .start_stage_session_stream(
                    id_wait.clone(),
                    Stage::Implement,
                    "ASK_PERMISSION Run cargo xtask lint before committing".into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        ..StreamStartOpts::default()
                    },
                )
                .await
                .expect("start wait session");
            let _ = client.launch_and_converse(s_wait.id.clone()).await;

            let (s_rev, _, _, _) = client
                .start_stage_session_stream(
                    id_review.clone(),
                    Stage::Validate,
                    "Check review column and code highlight separation".into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        ..StreamStartOpts::default()
                    },
                )
                .await
                .expect("start review session");
            let _ = client.launch_and_converse(s_rev.id.clone()).await;

            let _ = client
                .add_review_comment(AddReviewCommentRequest {
                    workstream_id: id_review.clone(),
                    path: "src/theme.rs".into(),
                    side: ReviewSide::Modified,
                    line: 10,
                    anchor_text: String::new(),
                    body: "Cyan accent reads cleanly next to the muted violet function name."
                        .into(),
                    parent_id: None,
                    reply_to_note_id: None,
                })
                .await;

            let docs = [
                (
                    "plan",
                    "Volt default theme rollout",
                    "---\ntitle: Volt default theme rollout\ntype: plan\nstatus: draft\nticket: https://github.com/BrightBlock/hyprlayer-app/pull/751\nauthor: lead\nrelated:\n  - https://docs.rs/gpui\n---\n\n# Volt Default Theme\n\nSwitch new installs and unpicked profiles to **Volt** while preserving explicit choices.\n\n## Palette Check\n\n```rust\npub fn volt_accent(dark: bool) -> u32 {\n    if dark { 0x61d6ff } else { 0x0a6888 }\n}\n```\n\n- Keep `info` steel blue so Review does not collide with Implementing.\n- Keep `brand` muted violet so functions stand apart from keywords.\n",
                ),
                (
                    "research",
                    "Contrast audit on near-black and steel surfaces",
                    "---\ntitle: Contrast audit on near-black and steel surfaces\ntype: research\nstatus: active\n---\n\nMeasured every surface pair for 4.5:1 text and 3:1 control edges.\n",
                ),
                (
                    "handoff",
                    "Quick settings theme picker handoff",
                    "---\ntitle: Quick settings theme picker handoff\ntype: handoff\nstatus: active\n---\n\nReplaced the three-segment bar with a Theme dropdown so Volt never switches off accidentally.\n",
                ),
                (
                    "pr",
                    "PR #745 Fix terminal agent restarts",
                    "---\ntitle: PR #745 Fix terminal agent restarts\ntype: pr\nstatus: implemented\n---\n\nMerged to main.\n",
                ),
            ];
            for (kind, title, body) in docs {
                let created = j
                    .call(
                        &client,
                        Request::CreateDoc {
                            input: CreateDocumentRequest {
                                project_repo_path: Some(project.clone()),
                                scope: "shared".into(),
                                doc_type: kind.into(),
                                title: title.into(),
                                date: "2026-12-29".into(),
                                ticket: None,
                                tags: vec![],
                            },
                        },
                    )
                    .await
                    .expect("create doc");
                let doc_id = text(&created, "/id");
                let resolved = j
                    .call(&client, Request::ResolveDocPath { id: doc_id })
                    .await
                    .expect("resolve doc");
                std::fs::write(PathBuf::from(text(&resolved, "")), body).expect("write doc");
            }
            let _ = client
                .message_lead(
                    project.clone(),
                    "Summarize Volt rollout readiness and contrast checks for PR #751.".into(),
                )
                .await;
            s_wait.id
        });

        let mut shell = CaptureShell::open(io, &sandbox, "main", false);
        let tile = format!("projects:{project}");
        shell.wait(SETTLE, |d| painted(d, &tile));
        shell.click(&tile);
        let card_review = format!("card:{id_review}");
        shell.wait(SETTLE, |d| painted(d, &card_review));

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
            * 1000.0;
        let entry = |ws_id: &str, title: &str, pr: u32, state: MergeEntryState| MergeEntry {
            workstream_id: ws_id.into(),
            title: title.into(),
            pr_number: pr,
            pr_url: format!("https://github.com/BrightBlock/hyprlayer-app/pull/{pr}"),
            method: MergeMethod::Squash,
            state,
            group_id: None,
            stacked_on: None,
            places: MergePlaces::default(),
            agent_fixing_since: None,
            github_checks_pending: false,
            last_failure: None,
        };
        let merge_line = MergeLine {
            project_path: project.clone(),
            target: "main".into(),
            state: MergeLineState::Running,
            groups: vec![],
            in_line: vec![
                entry(
                    &id_review,
                    "Separate review and info hues",
                    751,
                    MergeEntryState::Checking {
                        since: now - 45_000.0,
                    },
                ),
                entry(
                    &id_plan,
                    "Audit contrast across status tokens",
                    752,
                    MergeEntryState::Waiting { place: 2 },
                ),
            ],
            out: vec![entry(
                &id_merged,
                "Fix terminal restart race",
                745,
                MergeEntryState::Merged {
                    at: now - 120_000.0,
                },
            )],
        };
        let nav = shell
            .cx
            .read_entity(&shell.desktop, |d, _| d.navigation.clone());
        shell.cx.update_entity(&nav, |n, cx| {
            n.services.merge_lines.update(cx, |ml, cx| {
                ml.set_test_state(
                    Some(TestMergeState {
                        enabled: true,
                        lines: HashMap::from([(project.clone(), vec![merge_line.clone()])]),
                        previews: HashMap::new(),
                        methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
                        refuse_next: None,
                        actions: vec![],
                    }),
                    cx,
                );
            });
        });
        shell.cx.run_until_parked();
        shell.park_mouse();
        shell.save_volt_pair(&out, "03-merge-queue");

        let board_only = MergeLine {
            in_line: vec![],
            ..merge_line
        };
        shell.cx.update_entity(&nav, |n, cx| {
            n.services.merge_lines.update(cx, |ml, cx| {
                ml.set_test_state(
                    Some(TestMergeState {
                        enabled: true,
                        lines: HashMap::from([(project.clone(), vec![board_only])]),
                        previews: HashMap::new(),
                        methods: HashMap::from([(project.clone(), MergeMethod::Squash)]),
                        refuse_next: None,
                        actions: vec![],
                    }),
                    cx,
                );
            });
        });
        shell.cx.run_until_parked();
        shell.park_mouse();
        shell.save_volt_pair(&out, "01-board");
        shell.save_status_before(&out, "board");
        let _ = std::fs::copy(
            out.join("dark/01-board.png"),
            out.join("status/board-after-dark.png"),
        );
        let _ = std::fs::copy(
            out.join("light/01-board.png"),
            out.join("status/board-after-light.png"),
        );

        let _ = shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                nav.update(cx, |n, cx| {
                    n.state.lead_panel_hidden = false;
                    n.open_lead(&project, window, cx);
                });
            });
        shell.wait(SETTLE, |d| {
            painted(d, "lead-dock-expand") || painted(d, "lead-dock-panel")
        });
        if painted(&shell.dump(), "lead-dock-expand") {
            shell.click("lead-dock-expand");
        }
        shell.wait(SETTLE, |d| {
            d["shell"]["lead"]["dock"] == json!("open")
                && painted(d, "lead-dock-panel")
                && d["shell"]["lead"]["chat"].as_array().is_some_and(|rows| {
                    rows.iter().any(|r| {
                        r["text"]
                            .as_str()
                            .is_some_and(|s| s.contains("Volt dark and light"))
                    })
                })
        });
        shell.park_mouse();
        shell.save_volt_pair(&out, "02-lead");

        shell.click("rail-library");
        shell.wait(SETTLE, |d| {
            d["shell"]["library"]["list"]["total"]
                .as_u64()
                .is_some_and(|n| n >= 3)
        });
        let doc_click = shell.dump()["shell"]["library"]["list"]["rows"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|r| r["title"] == json!("Volt default theme rollout"))
                    .and_then(|r| r["id"].as_str())
                    .map(|id| format!("library-row:{id}"))
            });
        if let Some(row_id) = doc_click {
            shell.click(&row_id);
        }
        shell.wait(SETTLE, |d| painted(d, "fm-ticket"));
        shell.cx.advance_clock(Duration::from_millis(300));
        shell.save_volt_pair(&out, "04-library");

        shell.click("doc-rail-contents");
        shell.click("library-scope");
        shell.wait(SETTLE, |d| {
            painted(d, "library-picker-input")
                && painted(d, "fm-ticket")
                && painted(d, "fm-related-open:https://docs.rs/gpui")
        });
        shell.save_volt_pair(&out, "04b-library-links-focus");

        shell.cx.update_entity(&nav, |n, cx| {
            n.go(Route::Settings, cx);
        });
        shell.wait(SETTLE, |d| painted(d, "settings-nav:appearance"));
        shell.click("settings-nav:appearance");
        shell.wait(SETTLE, |d| painted(d, "settings:theme:volt"));
        shell.save_volt_pair(&out, "05-settings");

        let round3 = out.join("round3");
        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Auto, Mode::Dark);
        shell.save(&round3.join("settings-volt-auto-dark.png"));
        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Auto, Mode::Light);
        shell.save(&round3.join("settings-volt-auto-light.png"));
        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Light, Mode::Dark);
        shell.save(&round3.join("settings-volt-light.png"));
        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Dark, Mode::Light);
        shell.save(&round3.join("settings-volt-dark.png"));
        shell.set_volt(Mode::Dark);

        shell.click("quick-settings");
        shell.wait(SETTLE, |d| painted(d, "quick-settings:panel"));
        shell.save_volt_pair(&out, "05b-quick-settings");

        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Auto, Mode::Dark);
        shell.save(&round3.join("quick-settings-volt-auto-dark.png"));
        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Auto, Mode::Light);
        shell.save(&round3.join("quick-settings-volt-auto-light.png"));
        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Light, Mode::Dark);
        shell.save(&round3.join("quick-settings-volt-light.png"));
        shell.set_volt_tone(hyprlayer_desktop::appearance::VoltTone::Dark, Mode::Light);
        shell.save(&round3.join("quick-settings-volt-dark.png"));
        shell.set_volt(Mode::Dark);
        shell.click("quick-settings");

        shell.click("settings-nav:general");
        shell.wait(SETTLE, |d| {
            painted(d, "settings:general:default-harness:claude")
        });
        shell.save_volt_pair(&out, "05c-settings-general");

        let _ = shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                nav.update(cx, |n, cx| n.project_settings(&project, window, cx));
            });
        shell.wait(SETTLE, |d| painted(d, "psettings-nav:icon"));
        shell.click("psettings-nav:icon");
        shell.wait(SETTLE, |d| painted(d, "icon-choice:letters"));
        shell.click("icon-choice:letters");
        shell.wait(SETTLE, |d| painted(d, "icon-color:slate"));
        shell.save_volt_pair(&out, "05d-project-icon-swatches");
        shell.click("icon-choice:glyph");
        shell.wait(SETTLE, |d| painted(d, "icon-glyph:code"));
        shell.save_volt_pair(&out, "05e-project-icon-glyphs");
        let _ = shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                gpui_component::WindowExt::close_dialog(window, cx);
            });
        shell.cx.run_until_parked();

        let s_failed_id = io.handle().block_on(async {
            let (s_failed, _, _, _) = client
                .start_stage_session_stream(
                    id_failed.clone(),
                    Stage::Validate,
                    "FAIL_TURN Verify clippy on Volt theme".into(),
                    vec![],
                    StreamStartOpts {
                        harness: Some(Harness::Claude),
                        ..StreamStartOpts::default()
                    },
                )
                .await
                .expect("start failed session");
            let _ = client.launch_and_converse(s_failed.id.clone()).await;
            s_failed.id
        });
        let chip_failed = format!("sidebar-chip:{id_failed}:FAILED");
        shell.cx.update_entity(&nav, |n, cx| {
            n.open_tab(
                &id_failed,
                TabSpec::keyed(SESSION, s_failed_id.clone(), "Validate"),
                cx,
            );
        });
        shell.wait(SETTLE, |d| painted(d, &chip_failed));

        shell.cx.update_entity(&nav, |n, cx| {
            n.open_tab(
                &id_wait,
                TabSpec::keyed(SESSION, s_wait_id.clone(), "Implement"),
                cx,
            );
        });
        shell.wait(SETTLE, |d| {
            d["session"]["state"] == json!("awaiting_permission")
                || d["painted"].as_array().is_some_and(|ids| {
                    ids.iter()
                        .any(|id| id.as_str().is_some_and(|s| s.starts_with("permission:")))
                })
        });
        let chip_working = format!("sidebar-chip:{id_working}:WORKING");
        let chip_needs_you = format!("sidebar-chip:{id_wait}:NEEDS YOU");
        shell.wait(SETTLE, |d| {
            painted(d, &chip_working) && painted(d, &chip_needs_you) && painted(d, &chip_failed)
        });
        shell.save_volt_pair(&out, "06-permission");
        shell.save_critters_today(&out, "sidebar");
        shell.save_critters_volt(&out, "sidebar");
        let _ = std::fs::copy(
            out.join("dark/06-permission.png"),
            round3.join("sidebar-12-workstreams-dark.png"),
        );
        let _ = std::fs::copy(
            out.join("light/06-permission.png"),
            round3.join("sidebar-12-workstreams-light.png"),
        );

        shell.cx.update_entity(&nav, |n, cx| {
            if let Some(w) = n.workstream(&id_review, cx) {
                request_open_at(
                    &w.item,
                    Goto {
                        file: Some("src/theme.rs".into()),
                        ..Goto::default()
                    },
                    cx,
                );
            }
        });
        shell.wait(SETTLE, |d| !d["shell"]["review"].is_null());
        shell.save_volt_pair(&out, "07-diff");
        shell.save_status_before(&out, "diff");
        let _ = std::fs::copy(
            out.join("dark/07-diff.png"),
            out.join("status/diff-after-dark.png"),
        );
        let _ = std::fs::copy(
            out.join("light/07-diff.png"),
            out.join("status/diff-after-light.png"),
        );

        shell.click("review-submit");
        shell.wait(SETTLE, |d| painted(d, "review-submit-popover"));
        shell.save_volt_pair(&out, "07b-review-submit");
        shell.click("review-submit-cancel");

        let opened = shell.cx.update_entity(&nav, |n, cx| {
            n.open_terminal(
                &id_impl,
                Kind::Shell {
                    workstream: id_impl.clone(),
                },
                cx,
            )
        });
        assert!(opened, "open terminal tab");
        let term_id = shell.wait(SETTLE, |d| {
            d["shell"]["tabs"]["panes"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
                .any(|t| {
                    t["kind"] == json!("terminal") && t["view"]["frames"].as_u64().unwrap_or(0) > 0
                })
        });
        let tid = term_id["shell"]["tabs"]["panes"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
            .find(|t| t["kind"] == json!("terminal"))
            .and_then(|t| t["key"].as_str())
            .and_then(|k| k.split_once('@').map(|(_, id)| id.to_string()));
        if let Some(tid) = tid {
            let script = sandbox.root.join("volt-demo.sh");
            let body = format!(
                "#!/bin/sh\nclear\nprintf '\\033[1;34mvolt\\033[0m \\033[36m~/hyprlayer\\033[0m \\033[35m({branch_impl})\\033[0m\\n'\nprintf '\\033[32m✓\\033[0m cargo fmt --all --check\\n'\nprintf '\\033[32m✓\\033[0m cargo clippy --workspace --all-targets\\n'\nprintf '\\033[32m✓\\033[0m cargo xtask lint (ground fill contrast ok)\\n'\nprintf '\\033[33m!\\033[0m contrast audit: 180/180 pairs pass (text >= 4.5:1, controls >= 3.0:1)\\n'\nprintf '\\033[31m-\\033[0m previous default: System (#ececee / #111111)\\n'\nprintf '\\033[32m+\\033[0m new default: Volt   \\033[1;34maccent\\033[0m · \\033[36minfo\\033[0m · \\033[35mbrand\\033[0m\\n'\nprintf '\\033[90m19:15:00 ready for review\\033[0m\\n'\n"
            );
            std::fs::write(&script, body).expect("write terminal demo script");
            let cmd = format!("export PS1='volt$ '; sh '{}'\n", script.display());
            let _ = io
                .handle()
                .block_on(client.terminal_write(tid, keystrokes(&cmd)));
            shell.wait(SETTLE, |d| {
                d["shell"]["tabs"]["panes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
                    .filter(|t| t["kind"] == json!("terminal"))
                    .any(|t| {
                        t["view"]["painted"].as_array().is_some_and(|rows| {
                            rows.iter()
                                .any(|r| r.as_str().is_some_and(|s| s.contains("ready for review")))
                                && rows
                                    .iter()
                                    .any(|r| r.as_str().is_some_and(|s| s.starts_with("volt$")))
                        })
                    })
            });
        }
        shell.save_volt_pair(&out, "08-terminal");

        shell.click("rail-home");
        shell.wait(SETTLE, |d| super::page(d) == "home");
        shell.park_mouse();
        shell.save_volt_pair(&out, "00-home");

        let final_dir = out.join("final");
        for mode_dir in ["dark", "light"] {
            let dst = final_dir.join(mode_dir);
            let _ = std::fs::create_dir_all(&dst);
            for (src_name, dst_name) in [
                ("00-home.png", "home.png"),
                ("01-board.png", "board.png"),
                ("06-permission.png", "workstream.png"),
                ("05-settings.png", "settings.png"),
                ("09-setup.png", "setup.png"),
                ("08-terminal.png", "terminal.png"),
                ("07-diff.png", "diff.png"),
            ] {
                let _ = std::fs::copy(out.join(mode_dir).join(src_name), dst.join(dst_name));
            }
        }
    }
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

fn stage_agy_version(sandbox: &Sandbox, version: &str) -> std::path::PathBuf {
    let real = sandbox.root.join("bin").join(if cfg!(windows) {
        "agy-real.exe"
    } else {
        "agy-real"
    });
    if !real.exists() {
        let exe = Path::new(env!("CARGO_BIN_EXE_agy_stub"));
        std::fs::hard_link(exe, &real)
            .or_else(|_| hyprlayer_core::process::copy_executable(exe, &real))
            .expect("stage agy-real");
    }
    let real_sh = real.to_string_lossy().replace('\\', "/");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"{version}\"; exit 0; fi\nexec \"{real_sh}\" \"$@\"\n"
    );
    sandbox.stage_tool("antigravity", &script)
}

#[test]
fn gpui_settings_antigravity_lead() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    sandbox.stage_tool("codex", "#!/bin/sh\necho 'codex-cli 0.180.0'\n");
    stage_agy_version(&sandbox, "1.6.7");
    let mut j = Journey::new("gpui_settings_antigravity_lead", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let _project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

    let claude_entry = hyprlayer_core::settings::LeadModelSettings {
        model: Some("sonnet".into()),
        effort: Some("high".into()),
    };
    let codex_entry = hyprlayer_core::settings::LeadModelSettings {
        model: Some("gpt-6.2-sol".into()),
        effort: Some("medium".into()),
    };
    io.handle().block_on(async {
        let mut settings = client.get_app_settings().await.expect("get_app_settings");
        let lead = settings.agent_control.lead.get_or_insert_default();
        lead.set_model_settings(Harness::Claude, claude_entry.clone());
        lead.set_model_settings(Harness::Codex, codex_entry.clone());
        client
            .set_app_settings(settings)
            .await
            .expect("seed engine models");
    });

    let idle = |d: &Value| {
        d["shell"]["settings"]["store"]["pending"] == json!(0)
            && d["shell"]["settings"]["store"]["sending"] == json!(false)
    };
    let writes = |d: &Value| {
        d["shell"]["settings"]["store"]["writes"]
            .as_u64()
            .unwrap_or(0)
    };

    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1280.0, 2000.0);
    shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });

    j.step("Lead Engineer settings expose Antigravity and save model, effort, and permission mode");
    open_settings(&mut shell);
    shell.wait(SETTLE, |d| painted(d, "settings-nav:lead"));
    shell.click("settings-nav:lead");
    let (all_three, d_lead) = shell.wait(SETTLE, |d| {
        d["shell"]["settings"]["store"]["loaded"] == json!(true)
            && painted(d, "settings:agent-control:lead:harness:claude")
            && painted(d, "settings:agent-control:lead:harness:codex")
            && painted(d, "settings:agent-control:lead:harness:antigravity")
    });
    let w0 = writes(&d_lead);
    shell.click("settings:agent-control:lead:harness:antigravity");
    let (agy_loaded, d_agy) = shell.wait(SETTLE, |d| {
        idle(d)
            && writes(d) == w0 + 1
            && settings_page(d)["lead"]["harness"] == json!("antigravity")
            && settings_page(d)["antigravityLoaded"] == json!(true)
    });
    let w1 = writes(&d_agy);
    shell.click("settings:agent-control:lead:model");
    let (models_listed, _) = shell.wait(SETTLE, |d| {
        painted(d, "settings:agent-control:lead:model:gemini-4-neon")
            && painted(d, "settings:agent-control:lead:model:gemini-4-carbon")
    });
    shell.click("settings:agent-control:lead:model:gemini-4-neon");
    let (model_saved, d_model) = shell.wait(SETTLE, |d| idle(d) && writes(d) == w1 + 1);
    let w2 = writes(&d_model);
    shell.click("settings:agent-control:lead:effort");
    let (effort_listed, _) = shell.wait(SETTLE, |d| {
        painted(d, "settings:agent-control:lead:effort:low")
    });
    shell.click("settings:agent-control:lead:effort:low");
    let (effort_saved, d_effort) = shell.wait(SETTLE, |d| idle(d) && writes(d) == w2 + 1);
    let w3 = writes(&d_effort);
    shell.click("settings:agent-control:lead:permission-mode");
    let (perm_listed, _) = shell.wait(SETTLE, |d| {
        painted(d, "settings:agent-control:lead:permission-mode:acceptEdits")
    });
    shell.click("settings:agent-control:lead:permission-mode:acceptEdits");
    let (perm_saved, _) = shell.wait(SETTLE, |d| idle(d) && writes(d) == w3 + 1);
    let after = io.handle().block_on(server_settings(&mut j, &client));
    let lead_after = after.agent_control.lead();
    let agy_expected = hyprlayer_core::settings::LeadModelSettings {
        model: Some("gemini-4-neon".into()),
        effort: Some("low".into()),
    };
    j.guard(
        "Antigravity model, effort, and permission mode save without disturbing Claude or Codex entries",
        all_three
            && agy_loaded
            && models_listed
            && model_saved
            && effort_listed
            && effort_saved
            && perm_listed
            && perm_saved
            && lead_after.harness == Some(Harness::Antigravity)
            && lead_after.engine_models.get("antigravity") == Some(&agy_expected)
            && lead_after.engine_models.get("claude") == Some(&claude_entry)
            && lead_after.engine_models.get("codex") == Some(&codex_entry)
            && lead_after.permission_mode() == hyprlayer_core::PermissionMode::AcceptEdits,
        json!({
            "harness": lead_after.harness.map(|h| h.as_str()),
            "antigravity": lead_after.engine_models.get("antigravity"),
            "claudeKept": lead_after.engine_models.get("claude") == Some(&claude_entry),
            "codexKept": lead_after.engine_models.get("codex") == Some(&codex_entry),
            "permissionMode": lead_after.permission_mode().as_str(),
        }),
    );

    j.step("switching to Claude and back to Antigravity keeps saved model and effort");
    let w4 = writes(&shell.dump());
    shell.click("settings:agent-control:lead:harness:claude");
    let (to_claude, _) = shell.wait(SETTLE, |d| {
        idle(d) && writes(d) == w4 + 1 && settings_page(d)["lead"]["harness"] == json!("claude")
    });
    shell.click("settings:agent-control:lead:harness:antigravity");
    let (back_agy, d_back) = shell.wait(SETTLE, |d| {
        idle(d)
            && writes(d) == w4 + 2
            && settings_page(d)["lead"]["harness"] == json!("antigravity")
    });
    let lead_back = io
        .handle()
        .block_on(server_settings(&mut j, &client))
        .agent_control
        .lead();
    j.guard(
        "Antigravity model and effort stay selected after round-tripping through Claude",
        to_claude
            && back_agy
            && settings_page(&d_back)["lead"]["engineModels"]["antigravity"]
                == json!({ "model": "gemini-4-neon", "effort": "low" })
            && lead_back.engine_models.get("antigravity") == Some(&agy_expected),
        json!({
            "harness": settings_page(&d_back)["lead"]["harness"],
            "engineModel": settings_page(&d_back)["lead"]["engineModels"]["antigravity"],
        }),
    );

    j.step(
        "older server without antigravity_lead preserves saved Antigravity until explicit switch",
    );
    let old_proxy_dir = sandbox.root.join("p2");
    let old_proxy =
        hyprlayer_e2e::proxy::Proxy::start(io.handle(), &old_proxy_dir, sandbox.socket());
    old_proxy.hide_features(&["antigravity_lead"]);
    let mut old_shell = Shell::open_as(&io, &sandbox, "old", |c| {
        hyprlayer_desktop::config::Config {
            target: hyprlayer_client::hosts::Target::LocalProfile(old_proxy_dir.clone()),
            ..c
        }
    });
    old_shell.resize(1280.0, 2000.0);
    old_shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && !d["lists"]["projects"].is_null()
    });
    open_settings(&mut old_shell);
    old_shell.wait(SETTLE, |d| painted(d, "settings-nav:lead"));
    old_shell.click("settings-nav:lead");
    let (old_ready, d_old) = old_shell.wait(SETTLE, |d| {
        d["shell"]["settings"]["store"]["loaded"] == json!(true)
            && painted(d, "settings:agent-control:lead:harness:claude")
            && painted(d, "settings:agent-control:lead:enabled")
    });
    let agy_button_hidden = !painted(&d_old, "settings:agent-control:lead:harness:antigravity");
    let model_picker_hidden = !painted(&d_old, "settings:agent-control:lead:model");
    let shows_saved_agy = settings_page(&d_old)["lead"]["harness"] == json!("antigravity");
    let old_w0 = writes(&d_old);
    old_shell.click("settings:agent-control:lead:enabled");
    let (toggled, d_toggled) = old_shell.wait(SETTLE, |d| idle(d) && writes(d) == old_w0 + 1);
    let after_toggle = io
        .handle()
        .block_on(server_settings(&mut j, &client))
        .agent_control
        .lead();
    let old_w1 = writes(&d_toggled);
    old_shell.click("settings:agent-control:lead:harness:claude");
    let (switched_claude, _) = old_shell.wait(SETTLE, |d| idle(d) && writes(d) == old_w1 + 1);
    let after_switch = io
        .handle()
        .block_on(server_settings(&mut j, &client))
        .agent_control
        .lead();
    j.guard(
        "hides Antigravity option and model picker, preserves saved Antigravity on unrelated toggle, and switches on explicit Claude click",
        old_ready
            && agy_button_hidden
            && model_picker_hidden
            && shows_saved_agy
            && toggled
            && !after_toggle.enabled
            && after_toggle.harness == Some(Harness::Antigravity)
            && switched_claude
            && after_switch.harness == Some(Harness::Claude),
        json!({
            "agyButtonHidden": agy_button_hidden,
            "modelPickerHidden": model_picker_hidden,
            "dumpHarness": settings_page(&d_old)["lead"]["harness"],
            "enabledAfterToggle": after_toggle.enabled,
            "harnessAfterToggle": after_toggle.harness.map(|h| h.as_str()),
            "harnessAfterExplicitClick": after_switch.harness.map(|h| h.as_str()),
        }),
    );

    old_shell.quit();
    drop(old_proxy);
    shell.quit();
    drop(server);
    j.finish();
}
