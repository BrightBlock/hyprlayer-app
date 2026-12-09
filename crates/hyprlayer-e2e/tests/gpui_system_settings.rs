//! Settings' links to this machine on the effects recorder: the Hyprlayer card's Config row (copy,
//! Reveal in Finder, Edit config) and its Dismiss error, Claude's settings file, Codex's and
//! OpenCode's Open in Finder, the Browser card and the Interface and Code fonts. Tauri swallows a
//! failed reveal or open, so a failure shows nothing. Needs `--features gpui`.
#![cfg(unix)] // windows: not yet ported: its fake CLIs are `#!/bin/sh` scripts

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyprlayer_client::editors::{EditorKind, EditorTarget};
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_desktop::config::{Config, Editors};
use hyprlayer_desktop::effects::{self, Op};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use hyprlayer_ui::fonts;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);

const CONFIG: &str = "settings:general:config";
const BROWSER: &str = "settings:general:browser";
const CLAUDE_OPEN: &str = "settings:harness:claude:settings-open";

fn target(id: &str, name: &str, kind: EditorKind, open_with: Option<&str>) -> EditorTarget {
    EditorTarget {
        id: id.into(),
        name: name.into(),
        kind,
        open_with: open_with.map(str::to_string),
        icon_data_url: None,
    }
}

/// Finder names no app, so the pickers leave it out.
fn editors() -> Vec<EditorTarget> {
    vec![
        target("files", "Finder", EditorKind::Files, None),
        target("zed", "Zed", EditorKind::Editor, Some("Zed")),
    ]
}

fn browsers() -> Vec<EditorTarget> {
    vec![target(
        "firefox",
        "Firefox",
        EditorKind::Browser,
        Some("Firefox"),
    )]
}

fn effects_of(d: &Value) -> Vec<Value> {
    d["effects"].as_array().cloned().unwrap_or_default()
}

fn settings_page(d: &Value) -> &Value {
    &d["shell"]["settings"]["page"]
}

fn config_row(d: &Value) -> &Value {
    &settings_page(d)["hyprlayer"]["configRow"]
}

/// Runs `act`, then the one effect it records once that lands, and the dump then.
fn recorded(shell: &mut Shell, act: impl FnOnce(&mut Shell) -> bool) -> (Value, Value) {
    let before = effects_of(&shell.dump()).len();
    let acted = act(shell);
    let (_, d) = shell.wait(PAINT, |d| effects_of(d).len() > before);
    let effect = effects_of(&d).get(before).cloned().filter(|_| acted);
    (effect.unwrap_or(Value::Null), d)
}

/// Opens Settings at a section: from anywhere through quick settings' All settings link.
fn section(shell: &mut Shell, id: &str) -> bool {
    let on_page = shell.dump()["shell"]["route"]["page"] == json!("settings");
    let opened = on_page || {
        let (_, handled) = shell.chord("nav.settings");
        let link = "quick-settings:link:all-settings";
        let (shown, _) = shell.wait(SETTLE, |d| painted(d, link));
        handled && shown && shell.click(link)
    };
    let nav = format!("settings-nav:{id}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &nav));
    shell.click(&nav);
    let (there, _) = shell.wait(SETTLE, |d| d["shell"]["settings"]["section"] == json!(id));
    opened && listed && there
}

/// Opens a settings select and picks `value`; whether the option was there to click.
fn choose(shell: &mut Shell, select: &str, value: &str) -> bool {
    shell.click(select);
    let option = format!("{select}:{value}");
    let (listed, _) = shell.wait(PAINT, |d| painted(d, &option));
    listed && shell.click(&option)
}

/// An executable that prints `out` and exits `code`, as a binary override.
fn fake_binary(dir: &Path, name: &str, out: &str, code: i32) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\necho '{out}'\nexit {code}\n"))
        .expect("write the fake binary");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make the fake binary executable");
    path
}

fn no_toast(d: &Value) -> bool {
    d["shell"]["toast"].is_null() && !painted(d, "toast")
}

/// Body's and Meta's families, from the drive bridge's `fonts` op. The test platform's text system
/// has no faces, so whether they resolve is `gpui_fonts`'s check, on the real one.
fn resolved(shell: &mut Shell) -> Value {
    let answer = shell.ask(json!({ "op": "fonts" }));
    let token = |name: &str| {
        answer["tokens"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| t["token"] == json!(name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    json!({ "body": token("Body")["family"], "meta": token("Meta")["family"] })
}

/// Opens a web tab on the workstream and enters its URL; whether each stage showed, and the effect.
fn preview_link(shell: &mut Shell, project: &str, ws: &str) -> (bool, bool, bool, Value) {
    // Settings has no sidebar to click through.
    shell.nav(|n, _, cx| n.go(Route::workstream(project, ws), cx));
    let shown = |d: &Value, prefix: &str| {
        d["painted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|p| p.starts_with(prefix))
            .map(str::to_string)
    };
    let (page, d) = shell.wait(SETTLE, |d| {
        d["shell"]["route"]["page"] == json!("workstream") && shown(d, "tab-preview:").is_some()
    });
    shell.click(&shown(&d, "tab-preview:").unwrap_or_default());
    let (tab, d) = shell.wait(PAINT, |d| shown(d, "web-url:").is_some());
    let typed = shell.fill(&shown(&d, "web-url:").unwrap_or_default(), "localhost:3000");
    let (link, _) = recorded(shell, |s| {
        s.key("enter");
        true
    });
    (page, tab, typed, link)
}

fn setup(home: PathBuf) -> impl Fn(Config) -> Config {
    move |c| Config {
        editors: Editors::Fixed(editors()),
        browsers: Editors::Fixed(browsers()),
        home: Some(home.clone()),
        ..c
    }
}

#[test]
fn gpui_system_settings() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_system_settings", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let home = sandbox.root.join("desk-home");
    let mut shell = Shell::open_as(&io, &sandbox, "desktop", setup(home.clone()));
    // Tall enough to paint each settings page whole.
    shell.resize(1280.0, 2400.0);

    j.step("Config's path copies on click and says Copied");
    let about = section(&mut shell, "about");
    let (shown, d) = shell.wait(SETTLE, |d| {
        painted(d, &format!("{CONFIG}:path")) && painted(d, &format!("{CONFIG}:reveal"))
    });
    let path = settings_page(&d)["hyprlayer"]["config"]["Ready"]["path"].clone();
    j.guard(
        "a ready config shows its path with Reveal and Edit beside it",
        about && shown && path.is_string() && painted(&d, &format!("{CONFIG}:edit")),
        json!({ "path": path, "config": settings_page(&d)["hyprlayer"]["config"] }),
    );
    let (copied, d) = recorded(&mut shell, |s| s.click(&format!("{CONFIG}:path")));
    let shows = painted(&d, &format!("{CONFIG}:copied"));
    let (cleared, _) = shell.wait(PAINT, |d| {
        config_row(d)["copied"] == json!(false) && !painted(d, &format!("{CONFIG}:copied"))
    });
    j.guard(
        "the recorder holds a copy of the path, Copied shows, then clears",
        copied == json!({ "op": "copy", "text": path }) && shows && cleared,
        json!({ "effect": copied, "shown": shows, "cleared": cleared }),
    );

    j.step("a failed copy says nothing, as Tauri's unhandled write does");
    shell.cx.update(|cx| effects::fail(Op::Copy, true, cx));
    let (tried, d) = recorded(&mut shell, |s| s.click(&format!("{CONFIG}:path")));
    shell.cx.update(|cx| effects::fail(Op::Copy, false, cx));
    j.guard(
        "the copy is recorded, and no Copied or toast follows",
        tried["op"] == json!("copy")
            && !painted(&d, &format!("{CONFIG}:copied"))
            && no_toast(&d)
            && config_row(&d)["failed"].is_string(),
        json!({ "effect": tried, "row": config_row(&d), "toast": d["shell"]["toast"] }),
    );

    j.step("Reveal in Finder reveals the config");
    let (revealed, _) = recorded(&mut shell, |s| s.click(&format!("{CONFIG}:reveal")));
    j.guard(
        "the recorder holds a reveal of the config's path",
        revealed == json!({ "op": "reveal", "path": path }),
        json!({ "effect": revealed }),
    );
    shell.cx.update(|cx| effects::fail(Op::Reveal, true, cx));
    let (tried, d) = recorded(&mut shell, |s| s.click(&format!("{CONFIG}:reveal")));
    shell.cx.update(|cx| effects::fail(Op::Reveal, false, cx));
    j.guard(
        "a failed reveal is recorded and shows nothing",
        tried["op"] == json!("reveal") && no_toast(&d) && config_row(&d)["failed"].is_string(),
        json!({ "effect": tried, "row": config_row(&d) }),
    );

    j.step("Edit config lists Default app, then each detected app that names one");
    shell.click(&format!("{CONFIG}:edit"));
    let menu = format!("{CONFIG}:editors");
    let (open, d) = shell.wait(PAINT, |d| painted(d, &menu));
    j.guard(
        "the menu has Default app and Zed, not Finder",
        open && painted(&d, &format!("{menu}:default"))
            && painted(&d, &format!("{menu}:zed"))
            && !painted(&d, &format!("{menu}:files")),
        json!({ "editing": config_row(&d)["editing"] }),
    );
    // Tracked bounds are padding boxes: the panel's 1pt border sits outside.
    let (button, panel) = (
        shell.bounds_of(&format!("{CONFIG}:edit")),
        shell.bounds_of(&menu).map(|p| p.dilate(gpui::px(1.0))),
    );
    let placed = button.zip(panel).map(|(b, p)| {
        json!({
            "right": f32::from(p.right() - b.right()),
            "below": f32::from(p.top() - b.bottom()),
            "width": f32::from(p.size.width),
        })
    });
    j.guard(
        "it hangs end-aligned 4 under Edit config, at least 192 wide",
        placed.as_ref().is_some_and(|p| {
            let n = |k: &str| p[k].as_f64().unwrap_or(f64::NAN);
            n("right") == 0.0 && n("below") == 4.0 && n("width") >= 192.0
        }),
        json!({ "placed": placed }),
    );
    let (zed, d) = recorded(&mut shell, |s| s.click(&format!("{menu}:zed")));
    j.guard(
        "Zed opens the config with its app and the menu closes",
        zed == json!({ "op": "openPath", "path": path, "app": "Zed" })
            && !painted(&d, &menu)
            && config_row(&d)["picked"] == json!("Zed"),
        json!({ "effect": zed, "row": config_row(&d) }),
    );
    shell.click(&format!("{CONFIG}:edit"));
    shell.wait(PAINT, |d| painted(d, &menu));
    let (default, _) = recorded(&mut shell, |s| s.click(&format!("{menu}:default")));
    j.guard(
        "Default app opens it with the system's own app",
        default == json!({ "op": "openPath", "path": path, "app": null }),
        json!({ "effect": default }),
    );
    shell.cx.update(|cx| effects::fail(Op::OpenPath, true, cx));
    shell.click(&format!("{CONFIG}:edit"));
    shell.wait(PAINT, |d| painted(d, &menu));
    let (tried, d) = recorded(&mut shell, |s| s.click(&format!("{menu}:zed")));
    shell.cx.update(|cx| effects::fail(Op::OpenPath, false, cx));
    j.guard(
        "a failed open is recorded, closes the menu and shows nothing",
        tried["op"] == json!("openPath")
            && !painted(&d, &menu)
            && no_toast(&d)
            && config_row(&d)["failed"].is_string(),
        json!({ "effect": tried, "row": config_row(&d) }),
    );

    // A CLI that can't run fails the call (`repair.error`); one that runs and exits non-zero
    // reports a failed repair. Each has its own Dismiss error.
    let unrunnable = fake_binary(&sandbox.root, "unrunnable-hyprlayer", "nope", 3);
    let failing = sandbox.root.join("failing-hyprlayer");
    std::fs::write(
        &failing,
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'hyprlayer 9.9.9'; exit 0; }\necho 'repair broke' >&2\nexit 3\n",
    )
    .expect("write the failing CLI");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&failing, std::fs::Permissions::from_mode(0o755))
            .expect("make the failing CLI executable");
    }
    for (cli, note, what) in [
        (
            &unrunnable,
            "settings:general:repair:error",
            "a CLI that can't run",
        ),
        (
            &failing,
            "settings:general:repair:failed",
            "a CLI whose repair exits 3",
        ),
    ] {
        j.step(&format!(
            "{what}: Dismiss error clears the repair's failure"
        ));
        io.handle()
            .block_on(j.call(
                &client,
                Request::SetBinaryOverride {
                    kind: BinaryKind::Hyprlayer,
                    path: Some(cli.display().to_string()),
                },
            ))
            .expect("point the CLI at a failing one");
        let (offered, _) = shell.wait(SETTLE, |d| painted(d, "settings:general:repair"));
        shell.click("settings:general:repair");
        let (failed, d) = shell.wait(SETTLE, |d| painted(d, note));
        j.guard(
            "the failure shows with a Dismiss error button",
            offered && failed && painted(&d, &format!("{note}:dismiss")),
            json!({ "repair": settings_page(&d)["hyprlayer"]["repair"] }),
        );
        shell.click(&format!("{note}:dismiss"));
        let (dismissed, d) = shell.wait(PAINT, |d| {
            !painted(d, note) && settings_page(d)["hyprlayer"]["repair"].is_null()
        });
        j.guard(
            "the failure goes and the repair button is back",
            dismissed && painted(&d, "settings:general:repair"),
            json!({ "repair": settings_page(&d)["hyprlayer"]["repair"] }),
        );
    }

    j.step("the Browser card lists System default and each detected browser");
    section(&mut shell, "general");
    let (listed, d) = shell.wait(PAINT, |d| painted(d, BROWSER));
    j.guard(
        "System default is chosen, and Firefox is offered",
        listed
            && settings_page(&d)["browser"].is_null()
            && settings_page(&d)["browsers"]
                == json!([
                    { "value": "", "label": "System default" },
                    { "value": "Firefox", "label": "Firefox" },
                ]),
        json!({ "browser": settings_page(&d)["browser"], "browsers": settings_page(&d)["browsers"] }),
    );
    let picked = choose(&mut shell, BROWSER, "Firefox");
    let (chosen, _) = shell.wait(PAINT, |d| settings_page(d)["browser"] == json!("Firefox"));
    j.guard(
        "picking Firefox saves it",
        picked && chosen,
        json!({ "picked": picked }),
    );

    j.step("Codex and OpenCode reveal their binary, Claude opens its settings file");
    let tools = sandbox.root.join("tools");
    std::fs::create_dir_all(&tools).expect("create the tools dir");
    let codex = fake_binary(&tools, "codex", "codex-cli 0.200.0", 0);
    let opencode = fake_binary(&tools, "opencode", "2.5.0", 0);
    for (kind, bin) in [
        (BinaryKind::Codex, &codex),
        (BinaryKind::OpenCode, &opencode),
    ] {
        io.handle()
            .block_on(j.call(
                &client,
                Request::SetBinaryOverride {
                    kind,
                    path: Some(bin.display().to_string()),
                },
            ))
            .expect("override the binary");
    }
    let harnesses = section(&mut shell, "harnesses");
    for (tab, bin) in [("codex", &codex), ("opencode", &opencode)] {
        shell.click(&format!("settings:harness:{tab}"));
        let reveal = format!("settings:harness:{tab}:advanced:reveal");
        // Installed, Advanced starts closed.
        let advanced = format!("settings:harness:{tab}:advanced");
        let (_, d) = shell.wait(SETTLE, |d| {
            settings_page(d)[tab]["installed"] == json!(true) && painted(d, &advanced)
        });
        if settings_page(&d)[tab]["advanced"] != json!(true) {
            shell.click(&advanced);
        }
        let (shown, d) = shell.wait(PAINT, |d| painted(d, &reveal));
        let (revealed, _) = recorded(&mut shell, |s| s.click(&reveal));
        j.guard(
            &format!("{tab}'s Open in Finder reveals its binary"),
            harnesses
                && shown
                && revealed == json!({ "op": "reveal", "path": bin.display().to_string() }),
            json!({ "effect": revealed, "tab": settings_page(&d)[tab]["advanced"] }),
        );
    }
    shell.cx.update(|cx| effects::fail(Op::Reveal, true, cx));
    let (tried, d) = recorded(&mut shell, |s| {
        s.click("settings:harness:opencode:advanced:reveal")
    });
    shell.cx.update(|cx| effects::fail(Op::Reveal, false, cx));
    j.guard(
        "a failed reveal is recorded and shows nothing",
        tried["op"] == json!("reveal")
            && no_toast(&d)
            && settings_page(&d)["opencode"]["revealFailed"].is_string(),
        json!({ "effect": tried, "failed": settings_page(&d)["opencode"]["revealFailed"] }),
    );
    shell.click("settings:harness:claude");
    shell.wait(SETTLE, |d| painted(d, "settings:harness:claude:advanced"));
    shell.click("settings:harness:claude:advanced");
    let (shown, d) = shell.wait(PAINT, |d| painted(d, CLAUDE_OPEN));
    let settings_file = home.join(".claude/settings.json").display().to_string();
    let (opened, _) = recorded(&mut shell, |s| choose(s, CLAUDE_OPEN, "__default__"));
    let (in_zed, _) = recorded(&mut shell, |s| choose(s, CLAUDE_OPEN, "Zed"));
    j.guard(
        "Open in… opens this machine's ~/.claude/settings.json, by default or in Zed",
        shown
            && opened == json!({ "op": "openPath", "path": settings_file, "app": null })
            && in_zed == json!({ "op": "openPath", "path": settings_file, "app": "Zed" }),
        json!({ "default": opened, "zed": in_zed, "advanced": settings_page(&d)["claude"]["advanced"] }),
    );
    shell.cx.update(|cx| effects::fail(Op::OpenPath, true, cx));
    let (tried, d) = recorded(&mut shell, |s| choose(s, CLAUDE_OPEN, "Zed"));
    shell.cx.update(|cx| effects::fail(Op::OpenPath, false, cx));
    j.guard(
        "a failed open is recorded and shows nothing",
        tried["op"] == json!("openPath")
            && no_toast(&d)
            && settings_page(&d)["claude"]["openFailed"].is_string(),
        json!({ "effect": tried, "failed": settings_page(&d)["claude"]["openFailed"] }),
    );

    j.step("a link opens in the chosen browser");
    let ws = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Preview"));
    let ws_id = ws["item"]["id"].as_str().unwrap_or_default().to_string();
    let (page, tab, typed, link) = preview_link(&mut shell, &project, &ws_id);
    j.guard(
        "the web preview's URL opens in Firefox",
        page && tab
            && typed
            && link
                == json!({ "op": "openUrl", "url": "http://localhost:3000/", "browser": "Firefox" }),
        json!({ "effect": link, "tab": tab, "typed": typed }),
    );

    j.step("the Interface and Code fonts apply at once");
    let before = resolved(&mut shell);
    let appearance = section(&mut shell, "appearance");
    let sans = choose(&mut shell, "settings:interface-font", "geist");
    let mono = choose(&mut shell, "settings:code-font", "fira-code");
    let (picked, d) = shell.wait(PAINT, |d| {
        settings_page(d)["sansFont"] == json!("geist")
            && settings_page(d)["monoFont"] == json!("fira-code")
    });
    let after = resolved(&mut shell);
    j.guard(
        "Body and Meta move from Inter and JetBrains Mono to Geist and Fira Code",
        appearance
            && sans
            && mono
            && picked
            && before == json!({ "body": fonts::SANS, "meta": fonts::MONO })
            && after
                == json!({ "body": "Hyprlayer Geist", "meta": "Hyprlayer Fira Code" }),
        json!({ "before": before, "after": after, "page": { "sans": settings_page(&d)["sansFont"], "mono": settings_page(&d)["monoFont"] } }),
    );

    j.step("the browser and the fonts persist across a relaunch");
    let state = sandbox.root.join("desktop/config/native-client-state.json");
    let saved = (0..100).find_map(|_| {
        let raw: Value = std::fs::read_to_string(&state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())?;
        let done = raw["browser"] == json!("Firefox")
            && raw["appearance"]["sans_font"] == json!("geist")
            && raw["appearance"]["mono_font"] == json!("fira-code");
        if !done {
            std::thread::sleep(Duration::from_millis(100));
        }
        done.then_some(raw)
    });
    j.guard(
        "the client state file holds them",
        saved.is_some(),
        json!({ "browser": saved.as_ref().map(|r| r["browser"].clone()), "appearance": saved.as_ref().map(|r| r["appearance"].clone()) }),
    );
    // The relaunch has to read them back: the process-wide pick starts from the defaults.
    fonts::pick(0, 0);
    let mut shell = shell.reopen_as(&io, &sandbox, "desktop", setup(home.clone()));
    shell.resize(1280.0, 2400.0);
    let (connected, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let relaunched = resolved(&mut shell);
    let general = section(&mut shell, "general");
    let (read, d) = shell.wait(SETTLE, |d| painted(d, BROWSER));
    j.guard(
        "the relaunch draws Geist and Fira Code and the Browser card reads Firefox",
        connected
            && general
            && read
            && settings_page(&d)["browser"] == json!("Firefox")
            && relaunched == json!({ "body": "Hyprlayer Geist", "meta": "Hyprlayer Fira Code" }),
        json!({ "fonts": relaunched, "browser": settings_page(&d)["browser"] }),
    );
    let (_, _, _, link) = preview_link(&mut shell, &project, &ws_id);
    j.guard(
        "after the relaunch a link still opens in Firefox",
        link == json!({ "op": "openUrl", "url": "http://localhost:3000/", "browser": "Firefox" }),
        json!({ "effect": link }),
    );
    section(&mut shell, "general");
    shell.wait(SETTLE, |d| painted(d, BROWSER));
    choose(&mut shell, BROWSER, "");
    let (reset, d) = shell.wait(PAINT, |d| settings_page(d)["browser"].is_null());
    j.guard(
        "System default clears the choice",
        reset,
        json!({ "browser": settings_page(&d)["browser"] }),
    );

    shell.quit();
    j.finish();
}
