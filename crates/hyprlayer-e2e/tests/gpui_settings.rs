//! Settings through the GPUI shell: all eight themes and zoom, which persist across a relaunch,
//! and server settings changed by clicks and read back over an independent client
//! (`settings_persistence`). The CLI's `config.json` is never written. Needs `--features gpui`.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::Entity;
use hyprlayer_core::omarchy;
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::features::settings::store::{self, Settings};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Navigation;
use hyprlayer_e2e::desktop::{mac, page, painted, Shell};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);

/// `tokyo-night` from core's vendored Omarchy fixtures, as `~/.local/state/omarchy/current`.
fn stage_omarchy(sandbox: &Sandbox) -> std::path::PathBuf {
    let dir = sandbox.root.join("omarchy-current");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../hyprlayer-core/tests/fixtures/omarchy/tokyo-night/colors.toml");
    std::fs::create_dir_all(dir.join("theme")).expect("stage the Omarchy dir");
    std::fs::copy(&fixture, dir.join("theme").join("colors.toml")).expect("copy the palette");
    std::fs::write(dir.join("theme.name"), "tokyo-night\n").expect("name the theme");
    dir
}

fn select_all() -> &'static str {
    if mac() {
        "cmd-a"
    } else {
        "ctrl-a"
    }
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

#[test]
fn gpui_settings() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_settings", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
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
    let mut shell = Shell::open_with(&io, &sandbox, "proxy-2", Some(omarchy_dir));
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
    let dev_tools = !base.dev_tools;
    let store_entity = settings_store_of(&shell);
    shell
        .cx
        .update(|cx| store_entity.update(cx, |s, cx| s.save(move |a| a.dev_tools = dev_tools, cx)));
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
            && after.dev_tools == dev_tools
            && after.full_disk_access_notice_dismissed
            && !after.binary_overrides.contains_key(&BinaryKind::Ollama),
        json!({ "settled": settled, "landed": middle.get() }),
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
    let (back, _) = shell.wait(SETTLE, |d| {
        d["setup"].is_null() && painted(d, "settings:general:recaps")
    });
    j.guard(
        "it opens at step 1, and Exit returns to General",
        wizard && back,
        json!({ "step": step, "back": back }),
    );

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

    j.step("Agent control, Notifications and Advanced");
    open(shell, "agentControl", "settings:agent-control:access");
    shell.click("settings:agent-control:access");
    shell.click("settings:agent-control:access:full");
    open(shell, "notifications", "settings:notifications:sound");
    shell.click("settings:notifications:sound");
    open(shell, "advanced", "settings:advanced:dev-tools");
    shell.click("settings:advanced:dev-tools");
    let (settled, _) = shell.wait(SETTLE, idle);
    let read = io.handle().block_on(server_settings(j, client));
    j.guard(
        "Full access, sound off and developer tools on reach the server",
        settled
            && read.agent_control.level.as_str() == "full"
            && read.notifications.sound != before.notifications.sound
            && read.dev_tools != before.dev_tools,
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
            .settings_store
            .clone()
    })
}

fn settings_store(shell: &mut Shell) -> (Entity<Navigation>, Entity<Settings>) {
    shell.cx.read(|cx| {
        let nav = shell.desktop.read(cx).navigation.clone();
        let store = nav.read(cx).settings_store.clone();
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
