use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use hyprlayer_client::editors::{
    EditorKind, EditorTarget, Registry, SshDestination, detect_remote, launch, launch_remote,
};
use hyprlayer_client::hosts::{Host, Target};
use hyprlayer_client::ssh::Ssh;
use hyprlayer_desktop::config::{Config, Editors};
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{Shell, painted, relayed_ssh};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};

const SETTLE: Duration = Duration::from_secs(30);
const QUIET: Duration = Duration::from_secs(5);
const URL: &str = "https://example.com/hyprlayer";
const LISTED: [&str; 2] = ["vscode", "zed"];
const UNLISTED: [&str; 3] = ["chrome", "cursor", "windsurf"];
struct Fixture {
    registry: Registry,
    targets: Vec<(&'static str, String)>,
    terminal: Option<String>,
    fallbacks: Vec<(&'static str, String)>,
    appended: Option<String>,
    launched: PathBuf,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent dir")).expect("make the fixture dir");
    std::fs::write(path, text).expect("write the fixture");
}

// WHY: ssh refuses an included file that another account may write, as a host's folders can allow.
fn only_ours(file: &Path) {
    let mut command = if cfg!(windows) {
        let user = std::env::var("USERNAME").expect("USERNAME");
        let mut icacls = Command::new("icacls");
        icacls
            .arg(file)
            .args(["/inheritance:r", "/grant:r", &format!("{user}:F")])
            .args(["*S-1-5-18:F", "*S-1-5-32-544:F"]);
        icacls
    } else {
        let mut chmod = Command::new("chmod");
        chmod.arg("600").arg(file);
        chmod
    };
    let output = command.output().expect("change the file's permissions");
    assert!(output.status.success(), "{command:?}: {output:?}");
}

fn stub(bin: &Path, name: &str, launched: &Path) -> PathBuf {
    let path = bin.join(name);
    write(
        &path,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" > '{}'\n",
            launched.join(name).display()
        ),
    );
    let made = Command::new("chmod").arg("+x").arg(&path).status();
    assert!(made.is_ok_and(|s| s.success()), "make {name} executable");
    path
}

fn desktop_entry(dir: &Path, id: &str, body: &str) -> PathBuf {
    let path = dir.join("applications").join(format!("{id}.desktop"));
    write(&path, &format!("[Desktop Entry]\nType=Application\n{body}"));
    path
}

fn xdg(sandbox: &Sandbox, launched: PathBuf) -> Fixture {
    let (home, share, bin) = (
        sandbox.root.join("xdg/home"),
        sandbox.root.join("xdg/share"),
        sandbox.root.join("xdg/bin"),
    );
    let zeditor = stub(&bin, "zeditor", &launched);
    let code = stub(&bin, "code", &launched);
    let kitty = stub(&bin, "kitty", &launched);
    let firefox = stub(&bin, "firefox", &launched);
    let windsurf = stub(&bin, "windsurf", &launched);
    let insiders = stub(&bin, "code-insiders", &launched);
    let codium = stub(&bin, "codium", &launched);
    let subl = stub(&bin, "subl", &launched);
    let chromium = stub(&bin, "chromium", &launched);
    let zed = desktop_entry(
        &share,
        "dev.zed.Zed",
        &format!(
            "Name=Zed\nTryExec=zeditor\nExec={} %U\n\n[Desktop Action NewWorkspace]\nExec={} --new %U\n",
            zeditor.display(),
            zeditor.display()
        ),
    );
    let vscode = desktop_entry(
        &home,
        "com.microsoft.VSCode",
        &format!("Name=Visual Studio Code\nExec=\"{}\" %F\n", code.display()),
    );
    let terminal = desktop_entry(
        &share,
        "kitty",
        &format!(
            "Name=kitty\nCategories=System;TerminalEmulator;\nExec={}\n",
            kitty.display()
        ),
    );
    let browser = desktop_entry(
        &share,
        "firefox",
        &format!("Name=Firefox\nExec={} %u\n", firefox.display()),
    );
    desktop_entry(
        &share,
        "com.google.Chrome",
        "Name=Google Chrome\nExec=/opt/chrome-is-not-installed/chrome %U\n",
    );
    let insiders_entry = desktop_entry(
        &share,
        "code-insiders",
        &format!("Name=Code - Insiders\nExec='{}'\n", insiders.display()),
    );
    desktop_entry(
        &share,
        "codium",
        &format!(
            "Name=VSCodium\nTryExec=codium-is-not-installed\nExec={} %F\n",
            codium.display()
        ),
    );
    desktop_entry(
        &share,
        "sublime_text",
        "Name=Sublime Text\nExec=/opt/sublime_text/sublime_text %F\n",
    );
    let chromium_entry = desktop_entry(
        &share,
        "chromium",
        &format!(
            "Name=Chromium\nNoDisplay=true\nExec={}\n",
            chromium.display()
        ),
    );
    desktop_entry(
        &share,
        "cursor",
        "Name=Cursor\nTryExec=cursor-is-not-installed\nExec=cursor %F\n",
    );
    desktop_entry(&home, "windsurf", "Name=Windsurf\nHidden=true\n");
    desktop_entry(
        &share,
        "windsurf",
        &format!("Name=Windsurf\nExec={} %F\n", windsurf.display()),
    );
    let path = |p: PathBuf| p.display().to_string();
    Fixture {
        registry: Registry {
            data_dirs: vec![home, share],
            path: vec![bin],
            ..Registry::default()
        },
        targets: vec![
            ("vscode", path(vscode)),
            ("zed", path(zed)),
            ("firefox", path(browser)),
            ("chromium", path(chromium_entry)),
        ],
        terminal: Some(path(terminal)),
        fallbacks: vec![("vscodium", path(codium)), ("sublime", path(subl))],
        appended: Some(path(insiders_entry)),
        launched,
    }
}

fn bundle(dir: &Path, name: &str, id: Option<&str>) -> String {
    let app = dir.join(format!("{name}.app"));
    std::fs::create_dir_all(app.join("Contents/MacOS")).expect("make the bundle");
    if let Some(id) = id {
        write(
            &app.join("Contents/Info.plist"),
            &format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                 <key>CFBundleIdentifier</key><string>{id}</string></dict></plist>\n"
            ),
        );
    }
    app.display().to_string()
}

fn macos(sandbox: &Sandbox, launched: PathBuf) -> Fixture {
    let apps = sandbox.root.join("Applications");
    let zed = bundle(&apps, "Zed", Some("dev.zed.Zed"));
    let vscode = bundle(&apps, "Visual Studio Code", Some("com.microsoft.VSCode"));
    let kitty = bundle(&apps, "kitty", Some("net.kovidgoyal.kitty"));
    let firefox = bundle(&apps, "Firefox", Some("org.mozilla.firefox"));
    let chromium = bundle(
        &apps,
        "Chromium",
        Some("io.ungoogled-software.ungoogled-chromium"),
    );
    bundle(&apps, "Google Chrome", Some("com.example.chrome-fork"));
    bundle(&apps, "Cursor", None);
    bundle(&apps, "Windsurf", None);
    Fixture {
        registry: Registry {
            launch_services: false,
            app_dirs: vec![apps],
            ..Registry::default()
        },
        targets: vec![
            ("vscode", vscode),
            ("zed", zed),
            ("firefox", firefox),
            ("chromium", chromium),
        ],
        terminal: Some(kitty),
        fallbacks: Vec::new(),
        appended: None,
        launched,
    }
}

#[cfg(windows)]
fn write_hive(file: &Path, values: &[(String, &str, String)]) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{KEY_ALL_ACCESS, RegLoadAppKeyW};
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut raw = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and outlives the call, and on success `raw` is an open
    // handle that the `Key` below owns and closes, which unloads the hive.
    let status = unsafe { RegLoadAppKeyW(wide.as_ptr(), &mut raw, KEY_ALL_ACCESS, 0, 0) };
    let root = (status == 0)
        // SAFETY: as above.
        .then(|| unsafe { windows_registry::Key::from_raw(raw) })
        .expect("load the fixture hive");
    for (key, name, value) in values {
        root.create(key)
            .and_then(|k| k.set_string(name, value))
            .expect("write the fixture hive");
    }
}

#[cfg(not(windows))]
fn write_hive(_file: &Path, _values: &[(String, &str, String)]) {}

fn exe(path: PathBuf) -> String {
    write(&path, "");
    path.display().to_string()
}

fn windows(sandbox: &Sandbox, launched: PathBuf) -> Fixture {
    let apps = sandbox.root.join("apps");
    let hive = sandbox.root.join("registry").join("fixture.hiv");
    std::fs::create_dir_all(hive.parent().expect("a parent dir")).expect("make the hive dir");
    let app_paths = r"Software\Microsoft\Windows\CurrentVersion\App Paths";
    let uninstall = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    let code = exe(apps.join(r"Microsoft VS Code\Code.exe"));
    let zed = exe(apps.join(r"Zed\Zed.exe"));
    let firefox = exe(apps.join(r"Mozilla Firefox\firefox.exe"));
    let fork = exe(apps.join(r"Forkium\Application\chrome.exe"));
    let chromium = exe(apps.join(r"Chromium\Application\chrome.exe"));
    let at = |dir: &str| apps.join(dir).display().to_string();
    write_hive(
        &hive,
        &[
            (format!(r"{app_paths}\Code.exe"), "", code.clone()),
            (
                format!(r"{uninstall}\ZedFixture"),
                "DisplayName",
                "Zed".into(),
            ),
            (
                format!(r"{uninstall}\ZedFixture"),
                "InstallLocation",
                at("Zed"),
            ),
            (
                format!(r"{app_paths}\firefox.exe"),
                "",
                format!("\"{firefox}\""),
            ),
            (format!(r"{app_paths}\chrome.exe"), "", fork),
            (
                format!(r"{uninstall}\ChromiumFixture"),
                "DisplayName",
                "Chromium".into(),
            ),
            (
                format!(r"{uninstall}\ChromiumFixture"),
                "InstallLocation",
                at(r"Chromium\Application"),
            ),
            (
                format!(r"{uninstall}\CursorFixture"),
                "DisplayName",
                "Cursor (User)".into(),
            ),
            (
                format!(r"{uninstall}\CursorFixture"),
                "InstallLocation",
                at("cursor"),
            ),
            (
                format!(r"{app_paths}\Windsurf.exe"),
                "",
                at(r"Windsurf\Windsurf.exe"),
            ),
        ],
    );
    Fixture {
        registry: Registry {
            hive: Some(hive),
            software_keys: vec![r"HIVE\Software".into()],
            install_roots: vec![apps],
            ..Registry::default()
        },
        targets: vec![
            ("vscode", code),
            ("zed", zed),
            ("firefox", firefox),
            ("chromium", chromium),
        ],
        terminal: None,
        fallbacks: Vec::new(),
        appended: None,
        launched,
    }
}

fn fixture(sandbox: &Sandbox) -> Fixture {
    let launched = sandbox.root.join("launched");
    std::fs::create_dir_all(&launched).expect("make the launch log dir");
    if cfg!(target_os = "macos") {
        macos(sandbox, launched)
    } else if cfg!(windows) {
        windows(sandbox, launched)
    } else {
        xdg(sandbox, launched)
    }
}

fn target<'a>(fixture: &'a Fixture, id: &str) -> &'a str {
    fixture
        .targets
        .iter()
        .find(|(i, _)| *i == id)
        .map(|(_, t)| t.as_str())
        .expect("a fixture target")
}

fn items(d: &Value) -> Vec<Value> {
    d["shell"]["openIn"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn opener<'a>(items: &'a [Value], key: &str) -> Option<&'a str> {
    items
        .iter()
        .find(|i| i["key"] == json!(key))
        .and_then(|i| i["openWith"].as_str())
}

fn keys(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| i["key"].as_str().map(str::to_string))
        .collect()
}

fn started(fixture: &Fixture, open_with: &str, target: &str) -> Value {
    let command = match launch(open_with, target) {
        Ok(command) => command,
        Err(e) => return json!({ "error": e }),
    };
    if cfg!(any(target_os = "macos", windows)) {
        json!({
            "program": command.get_program().to_string_lossy(),
            "args": command.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        })
    } else {
        ran_stub(fixture, command)
    }
}

fn ran_stub(fixture: &Fixture, mut command: Command) -> Value {
    let program = PathBuf::from(command.get_program());
    let log = fixture
        .launched
        .join(program.file_name().unwrap_or_default());
    let _ = std::fs::remove_file(&log);
    let ran = command.status().map(|s| s.success()).unwrap_or(false);
    let deadline = Instant::now() + SETTLE;
    while !log.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    json!({ "ran": ran, "cwd": lines.first(), "args": lines.get(1..).unwrap_or_default() })
}

fn opens(fixture: &Fixture, open_with: &str, target: &str, as_cwd: bool) -> (bool, Value) {
    let got = started(fixture, open_with, target);
    let want = if cfg!(target_os = "macos") {
        json!({ "program": "/usr/bin/open", "args": ["-a", open_with, target] })
    } else if cfg!(windows) {
        json!({ "program": open_with, "args": [target] })
    } else if as_cwd {
        json!({ "ran": true, "cwd": target, "args": [] })
    } else {
        let cwd = if Path::new(target).is_dir() {
            json!(target)
        } else {
            got["cwd"].clone()
        };
        json!({ "ran": true, "cwd": cwd, "args": [target] })
    };
    (got == want, got)
}

fn register_brave(fixture: &Fixture) -> String {
    if cfg!(target_os = "macos") {
        bundle(
            &fixture.registry.app_dirs[0],
            "Brave Browser",
            Some("com.brave.Browser"),
        )
    } else if cfg!(windows) {
        exe(fixture.registry.install_roots[0]
            .join(r"BraveSoftware\Brave-Browser\Application\brave.exe"))
    } else {
        let bin = stub(
            &fixture.registry.path[0],
            "brave-browser",
            &fixture.launched,
        );
        desktop_entry(
            &fixture.registry.data_dirs[1],
            "brave-browser",
            &format!("Name=Brave\nExec={} %U\n", bin.display()),
        )
        .display()
        .to_string()
    }
}

fn verdict(ok: bool, got: Value) -> Value {
    if ok { json!("as registered") } else { got }
}

fn saved_browser(state_file: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(state_file).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value["browser"].as_str().map(str::to_string)
}

fn wait_saved_browser(state_file: &Path, want: &str) -> Option<String> {
    let deadline = Instant::now() + SETTLE;
    loop {
        let got = saved_browser(state_file);
        if got.as_deref() == Some(want) || Instant::now() >= deadline {
            return got;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn open_general_settings(shell: &mut Shell) -> bool {
    let (connected, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let (_, chorded) = shell.chord("nav.settings");
    let link = "quick-settings:link:all-settings";
    shell.wait(SETTLE, |d| painted(d, link));
    connected && chorded && shell.click(link)
}

fn open_url_effect(shell: &mut Shell) -> Value {
    let before = effects_len(&shell.dump());
    shell.cx.update(|cx| {
        hyprlayer_desktop::effects::open_link(URL.into(), cx);
    });
    let (_, d) = shell.wait(SETTLE, |d| effects_len(d) > before);
    d["effects"]
        .as_array()
        .and_then(|e| e.get(before).cloned())
        .unwrap_or(Value::Null)
}

fn legacy_firefox_value() -> &'static str {
    if cfg!(target_os = "macos") {
        "Firefox"
    } else {
        "firefox"
    }
}

fn legacy_second_browser_value() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        ("org.mozilla.firefox", "firefox")
    } else if cfg!(windows) {
        ("firefox.exe", "firefox")
    } else {
        ("chromium-browser", "chromium")
    }
}

fn legacy_unmatched_chrome() -> (&'static str, EditorTarget) {
    let (saved, open_with) = if cfg!(target_os = "macos") {
        ("Google Chrome", "/Applications/Google Chrome Beta.app")
    } else if cfg!(windows) {
        (
            "google-chrome",
            r"C:\Program Files\Google\Chrome Beta\Application\chrome.exe",
        )
    } else {
        (
            "google-chrome",
            "/usr/share/applications/google-chrome-beta.desktop",
        )
    };
    (
        saved,
        EditorTarget {
            id: "chrome-beta".into(),
            name: "Google Chrome Beta".into(),
            kind: EditorKind::Browser,
            open_with: Some(open_with.into()),
            icon_data_url: None,
        },
    )
}

#[test]
fn gpui_open_in() {
    let io = hyprlayer_desktop::io::Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_open_in", &sandbox);
    let fixture = fixture(&sandbox);
    for (id, target) in &fixture.targets {
        j.alias(target.clone(), format!("${}", id.to_uppercase()));
    }
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));

    let registry = fixture.registry.clone();
    let mut shell = Shell::open_as(&io, &sandbox, "open-in", |c| Config {
        editors: Editors::Detect(registry.clone()),
        browsers: Editors::Detect(registry),
        ..c
    });
    shell.resize(1400.0, 860.0);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);

    j.step("Open in lists the editors the registry holds, each naming its registered target");
    let (detected, d) = shell.wait(SETTLE, |d| {
        painted(d, "open-in") && opener(&items(d), "zed").is_some()
    });
    let listed = items(&d);
    let named: Value = LISTED
        .iter()
        .map(|id| (id.to_string(), json!(opener(&listed, id))))
        .collect::<serde_json::Map<_, _>>()
        .into();
    j.guard(
        "Zed and VS Code are listed with their registered launch targets",
        detected
            && LISTED
                .iter()
                .all(|id| opener(&listed, id) == Some(target(&fixture, id))),
        named,
    );
    let hidden: Vec<&str> = UNLISTED
        .iter()
        .copied()
        .filter(|id| keys(&listed).iter().any(|k| k == id))
        .collect();
    j.guard(
        "an entry the registry hides, masks, or whose program is gone is not listed",
        hidden.is_empty(),
        json!({ "listed": hidden }),
    );
    let terminal_ok = match &fixture.terminal {
        Some(t) => opener(&listed, "kitty") == Some(t.as_str()),
        None => !listed.iter().any(|i| i["key"] == json!("kitty")),
    };
    j.guard(
        "a registered terminal is listed where this platform detects terminals",
        terminal_ok,
        verdict(terminal_ok, json!({ "keys": keys(&listed) })),
    );

    j.step("choosing Zed opens the project with the registered target");
    let clicked = shell.click("open-in") && {
        shell.wait(SETTLE, |d| painted(d, "open-in:item:zed"));
        shell.click("open-in:item:zed")
    };
    let (recorded, d) = shell.wait(SETTLE, |d| {
        d["effects"]
            .as_array()
            .is_some_and(|e| e.iter().any(|e| e["op"] == json!("openPath")))
    });
    let effect = d["effects"]
        .as_array()
        .and_then(|e| {
            e.iter()
                .rev()
                .find(|e| e["op"] == json!("openPath"))
                .cloned()
        })
        .unwrap_or(Value::Null);
    j.guard(
        "the open effect names the project and Zed's registered target",
        clicked
            && recorded
            && effect["app"] == json!(target(&fixture, "zed"))
            && effect["path"] == json!(project),
        json!({ "app": effect["app"], "path": effect["path"] }),
    );
    let zed = target(&fixture, "zed").to_string();
    let vscode = target(&fixture, "vscode").to_string();
    let (zed_ok, zed_got) = opens(&fixture, &zed, &project, false);
    let (code_ok, code_got) = opens(&fixture, &vscode, &project, false);
    j.guard(
        "each editor's launch hands it the project folder",
        zed_ok && code_ok,
        json!({ "zed": verdict(zed_ok, zed_got), "vscode": verdict(code_ok, code_got) }),
    );
    let missed: serde_json::Map<String, Value> = fixture
        .fallbacks
        .iter()
        .filter(|(id, want)| opener(&listed, id) != Some(want.as_str()))
        .map(|(id, _)| (id.to_string(), json!(opener(&listed, id))))
        .chain(fixture.appended.iter().filter_map(|entry| {
            let (ok, got) = opens(&fixture, entry, &project, false);
            (!ok || opener(&listed, "vscode-insiders") != Some(entry.as_str()))
                .then(|| ("vscode-insiders".to_string(), got))
        }))
        .collect();
    j.guard(
        "an entry with no field code gets the folder appended, and one whose TryExec or program is missing yields to PATH",
        missed.is_empty(),
        verdict(missed.is_empty(), missed.into()),
    );
    let (term_ok, term_got) = match &fixture.terminal {
        Some(t) => opens(&fixture, t, &project, true),
        None => (true, Value::Null),
    };
    j.guard(
        "a terminal opens in the project folder rather than running it",
        term_ok,
        verdict(term_ok, term_got),
    );

    j.step("a failed open offers Try again, and the retry that works closes the message");
    let fail_opens = |shell: &mut Shell, on| {
        shell.nav(move |_, _, cx| hyprlayer_desktop::effects::fail_opens(on, cx));
    };
    let opened = |d: &Value| {
        (d["effects"].as_array().into_iter().flatten())
            .filter(|e| e["op"] == json!("openPath"))
            .count()
    };
    fail_opens(&mut shell, true);
    let clicked = shell.click("open-in") && {
        shell.wait(SETTLE, |d| painted(d, "open-in:item:zed"));
        shell.click("open-in:item:zed")
    };
    let toast = |d: &Value| d["shell"]["toast"]["message"].clone();
    let (told, d) = shell.wait(SETTLE, |d| painted(d, "toast:action"));
    let (message, tries) = (toast(&d), opened(&d));
    let again = shell.click("toast:action");
    let (still, d) = shell.wait(SETTLE, |d| {
        opened(d) == tries + 1 && painted(d, "toast:action")
    });
    let kept = toast(&d);
    fail_opens(&mut shell, false);
    let last = shell.click("toast:action");
    let (closed, d) = shell.wait(QUIET, |d| toast(d).is_null());
    j.guard(
        "the message stays while the retry fails and goes once it works",
        clicked
            && told
            && again
            && still
            && kept == message
            && last
            && closed
            && opened(&d) == tries + 2,
        json!({ "message": message, "afterFailedRetry": kept, "afterRetry": toast(&d) }),
    );

    j.step(
        "Try again opens the failed folder in the chosen app from Home and from another project",
    );
    let second = sandbox.fixture_repo("second", &[("README.md", "# second\n")]);
    let second = sandbox.as_given(&second).display().to_string();
    let second = io
        .handle()
        .block_on(client.import_project(second, None, None, None, None, None))
        .expect("import_project")
        .path;
    let second_row = format!("projects:{second}");
    let (listed, _) = shell.wait(SETTLE, |d| painted(d, &second_row));
    let retried = [Route::Home, Route::project(&second)].map(|elsewhere| {
        fail_opens(&mut shell, true);
        shell.click(&project_row);
        shell.wait(SETTLE, |d| painted(d, "open-in"));
        shell.click("open-in");
        shell.wait(SETTLE, |d| painted(d, "open-in:item:zed"));
        shell.click("open-in:item:zed");
        let (_, d) = shell.wait(SETTLE, |d| painted(d, "toast:action"));
        let tries = opened(&d);
        fail_opens(&mut shell, false);
        shell.nav(move |n, _, cx| n.go(elsewhere, cx));
        shell.wait(SETTLE, |d| d["shell"]["route"]["project"] != json!(project));
        shell.click("toast:action");
        let (closed, d) = shell.wait(QUIET, |d| toast(d).is_null());
        let last = (d["effects"].as_array().into_iter().flatten())
            .rfind(|e| e["op"] == json!("openPath"))
            .cloned()
            .unwrap_or_default();
        json!({
            "page": d["shell"]["route"]["page"],
            "opens": opened(&d) - tries,
            "path": last["path"],
            "app": last["app"],
            "closed": closed,
        })
    });
    j.guard(
        "each retry opens the first project's folder in Zed, and only then closes the message",
        listed
            && retried.iter().all(|r| {
                r["opens"] == 1
                    && r["path"] == json!(project)
                    && r["app"] == json!(target(&fixture, "zed"))
                    && r["closed"] == true
            }),
        json!(retried),
    );
    shell.click(&project_row);

    j.step("Settings' Browser card offers the registered browsers");
    let before_settings = shell.nav(|n, _, _| n.browsers().ok().map(<[_]>::len));
    j.guard(
        "starting with no saved browser runs no browser detection before Settings opens",
        before_settings == Some(0),
        json!({ "detected": before_settings }),
    );
    let (_, chorded) = shell.chord("nav.settings");
    let link = "quick-settings:link:all-settings";
    shell.wait(SETTLE, |d| painted(d, link));
    let opened = chorded && shell.click(link);
    let firefox = target(&fixture, "firefox").to_string();
    let chromium = target(&fixture, "chromium").to_string();
    let offers = |b: &[Value]| {
        b.len() == 3
            && [&firefox, &chromium]
                .iter()
                .all(|t| b.iter().any(|c| c["value"] == json!(t)))
    };
    let (offered, d) = shell.wait(SETTLE, |d| {
        d["shell"]["settings"]["page"]["browsers"]
            .as_array()
            .is_some_and(|b| offers(b))
    });
    let choices = d["shell"]["settings"]["page"]["browsers"].clone();
    j.guard(
        "Firefox and Chromium are choices whose values are their registered targets, and nothing else is",
        opened && offered,
        choices,
    );
    let (url_ok, url_got) = opens(&fixture, &firefox, URL, false);
    let (bare_ok, bare_got) = opens(&fixture, &chromium, URL, false);
    j.guard(
        "a link opens in each with the URL as its argument",
        url_ok && bare_ok,
        json!({ "firefox": verdict(url_ok, url_got), "chromium": verdict(bare_ok, bare_got) }),
    );

    let (_, left) = shell.chord("nav.back");
    let (away, _) = shell.wait(SETTLE, |d| d["shell"]["route"]["page"] != json!("settings"));
    let brave = register_brave(&fixture);
    j.alias(brave.clone(), "$BRAVE");
    let reopened = open_general_settings(&mut shell);
    let (refreshed, d) = shell.wait(SETTLE, |d| {
        d["shell"]["settings"]["page"]["browsers"]
            .as_array()
            .is_some_and(|b| {
                b.len() == 4
                    && b.iter()
                        .any(|c| c["value"] == json!(brave) && c["label"] == json!("Brave"))
            })
    });
    j.guard(
        "a browser registered while the app runs appears after Settings is reopened",
        left && away && reopened && refreshed,
        d["shell"]["settings"]["page"]["browsers"].clone(),
    );

    shell.quit();

    j.step("a saved legacy browser choice maps to its registered target for display and links");
    let legacy_firefox = legacy_firefox_value();
    let legacy_state = sandbox.root.join("lb/config/native-client-state.json");
    write(
        &legacy_state,
        &json!({ "browser": legacy_firefox }).to_string(),
    );
    let registry = fixture.registry.clone();
    let mut legacy = Shell::open_as(&io, &sandbox, "lb", |c| Config {
        browsers: Editors::Detect(registry),
        ..c
    });
    legacy.resize(1400.0, 860.0);
    let opened = open_general_settings(&mut legacy);
    let (offered, d) = legacy.wait(SETTLE, |d| {
        d["shell"]["settings"]["page"]["browsers"]
            .as_array()
            .is_some_and(|b| {
                [&firefox, &chromium]
                    .iter()
                    .all(|t| b.iter().any(|c| c["value"] == json!(t)))
            })
    });
    let selected = d["shell"]["settings"]["page"]["browser"]
        .as_str()
        .map(str::to_string);
    let matched_label = d["shell"]["settings"]["page"]["browsers"]
        .as_array()
        .and_then(|choices| {
            choices
                .iter()
                .find(|c| c["value"].as_str() == selected.as_deref())
                .and_then(|c| c["label"].as_str())
                .map(str::to_string)
        });
    let kept_on_disk = saved_browser(&legacy_state).as_deref() == Some(legacy_firefox);
    let display_ok = opened
        && offered
        && selected.as_deref() == Some(firefox.as_str())
        && matched_label.as_deref() == Some("Firefox");
    j.guard(
        "Settings displays and selects Firefox for the legacy saved value without rewriting it on disk",
        display_ok && kept_on_disk,
        json!({
            "selected": verdict(selected.as_deref() == Some(firefox.as_str()), json!(selected)),
            "label": matched_label,
            "keptOnDisk": kept_on_disk,
        }),
    );
    let link_effect = open_url_effect(&mut legacy);
    let link_ok = link_effect == json!({ "op": "openUrl", "url": URL, "browser": firefox });
    j.guard(
        "opening a link uses the detected Firefox target",
        link_ok,
        verdict(link_ok, link_effect),
    );
    let option_id = format!("settings:general:browser:{chromium}");
    let picked = legacy.click("settings:general:browser")
        && legacy.wait(SETTLE, |d| painted(d, &option_id)).0
        && legacy.click(&option_id);
    let (updated, d) = legacy.wait(SETTLE, |d| {
        d["shell"]["settings"]["page"]["browser"] == json!(chromium)
    });
    let rewritten = wait_saved_browser(&legacy_state, &chromium);
    j.guard(
        "picking Chromium updates the selection and rewrites the saved value to the registered target",
        picked && updated && rewritten.as_deref() == Some(chromium.as_str()),
        json!({
            "selected": d["shell"]["settings"]["page"]["browser"],
            "saved": rewritten,
        }),
    );
    let docs_id = "settings:harness:claude:chrome:docs";
    let before_docs = legacy.dump()["effects"].as_array().map_or(0, Vec::len);
    let opened_harnesses =
        legacy.click("settings-nav:harnesses") && legacy.wait(SETTLE, |d| painted(d, docs_id)).0;
    let clicked_docs = opened_harnesses && legacy.click(docs_id);
    let (docs_opened, d_docs) = legacy.wait(SETTLE, |d| {
        d["effects"]
            .as_array()
            .is_some_and(|e| e.len() > before_docs)
    });
    let docs_effect = d_docs["effects"]
        .as_array()
        .and_then(|e| e.last())
        .cloned()
        .unwrap_or(Value::Null);
    let docs_ok = clicked_docs
        && docs_opened
        && docs_effect["op"] == json!("openUrl")
        && docs_effect["browser"] == json!(chromium);
    j.guard(
        "Docs links in Settings open in the chosen browser",
        docs_ok,
        verdict(docs_ok, docs_effect),
    );
    legacy.quit();

    let (second_saved, second_id) = legacy_second_browser_value();
    let second_target = target(&fixture, second_id).to_string();
    let second_state = sandbox.root.join("ln/config/native-client-state.json");
    write(
        &second_state,
        &json!({ "browser": second_saved }).to_string(),
    );
    let detected_fixed = vec![
        EditorTarget {
            id: "firefox".into(),
            name: "Firefox".into(),
            kind: EditorKind::Browser,
            open_with: Some(firefox.clone()),
            icon_data_url: None,
        },
        EditorTarget {
            id: "chromium".into(),
            name: "Chromium".into(),
            kind: EditorKind::Browser,
            open_with: Some(chromium.clone()),
            icon_data_url: None,
        },
    ];
    let mut no_settings = Shell::open_as(&io, &sandbox, "ln", |c| Config {
        browsers: Editors::Fixed(detected_fixed),
        ..c
    });
    let second_effect = open_url_effect(&mut no_settings);
    let second_kept = saved_browser(&second_state).as_deref() == Some(second_saved);
    let second_ok = second_effect
        == json!({ "op": "openUrl", "url": URL, "browser": second_target })
        && second_kept;
    j.guard(
        "a bundle id or program file name resolves for links without opening Settings or rewriting disk",
        second_ok,
        verdict(
            second_ok,
            json!({ "effect": second_effect, "keptOnDisk": second_kept }),
        ),
    );
    no_settings.quit();

    let (unmatched_saved, beta_target) = legacy_unmatched_chrome();
    let unmatched_state = sandbox.root.join("lu/config/native-client-state.json");
    write(
        &unmatched_state,
        &json!({ "browser": unmatched_saved }).to_string(),
    );
    let mut unmatched = Shell::open_as(&io, &sandbox, "lu", |c| Config {
        browsers: Editors::Fixed(vec![beta_target]),
        ..c
    });
    unmatched.resize(1400.0, 860.0);
    let unmatched_effect = open_url_effect(&mut unmatched);
    let opened = open_general_settings(&mut unmatched);
    let (shown, d) = unmatched.wait(SETTLE, |d| {
        d["shell"]["settings"]["page"]["browsers"]
            .as_array()
            .is_some_and(|b| b.len() == 2)
    });
    let unmatched_selected = d["shell"]["settings"]["page"]["browser"]
        .as_str()
        .map(str::to_string);
    let unmatched_label = d["shell"]["settings"]["page"]["browserLabel"]
        .as_str()
        .map(str::to_string);
    let unmatched_kept = saved_browser(&unmatched_state).as_deref() == Some(unmatched_saved);
    let unmatched_ok = opened
        && shown
        && unmatched_selected.as_deref() == Some(unmatched_saved)
        && unmatched_label.as_deref() == Some("Google Chrome (not installed)")
        && unmatched_kept
        && unmatched_effect == json!({ "op": "openUrl", "url": URL, "browser": unmatched_saved });
    j.guard(
        "an unmatched legacy value shows a readable label instead of a raw path, stays on disk, and still opens links as before",
        unmatched_ok,
        verdict(
            unmatched_ok,
            json!({
                "selected": unmatched_selected,
                "label": unmatched_label,
                "keptOnDisk": unmatched_kept,
                "effect": unmatched_effect,
            }),
        ),
    );
    unmatched.quit();

    let missing_state = sandbox
        .root
        .join("lu-detect/config/native-client-state.json");
    write(
        &missing_state,
        &json!({ "browser": unmatched_saved }).to_string(),
    );
    let mut detected_missing = Shell::open_as(&io, &sandbox, "lu-detect", |c| Config {
        browsers: Editors::Detect(Registry::default()),
        ..c
    });
    detected_missing.resize(1400.0, 860.0);
    let opened_missing = open_general_settings(&mut detected_missing);
    let (marked_missing, d_missing) = detected_missing.wait(SETTLE, |d| {
        d["shell"]["settings"]["page"]["browserLabel"] == json!("Google Chrome (not installed)")
    });
    j.guard(
        "after real browser detection finishes, a removed browser shows (not installed)",
        opened_missing && marked_missing,
        json!({ "label": d_missing["shell"]["settings"]["page"]["browserLabel"] }),
    );
    detected_missing.quit();

    let helium_root = sandbox.root.join("helium-detect");
    let helium_registry = {
        #[cfg(target_os = "macos")]
        {
            let apps = helium_root.join("apps");
            let plist = apps.join("Helium.app/Contents/Info.plist");
            write(
                &plist,
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>net.imput.helium</string></dict></plist>",
            );
            Registry {
                app_dirs: vec![apps],
                ..Registry::default()
            }
        }
        #[cfg(target_os = "windows")]
        {
            let install = helium_root.join("install");
            write(&install.join("Helium\\helium.exe"), "");
            Registry {
                install_roots: vec![install],
                ..Registry::default()
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let bin = helium_root.join("bin");
            let exe = bin.join("helium");
            write(&exe, "#!/bin/sh\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755));
            }
            Registry {
                path: vec![bin],
                ..Registry::default()
            }
        }
    };
    let helium_found = hyprlayer_client::editors::detect_browsers(&helium_registry)
        .iter()
        .any(|b| b.id == "helium" && b.name == "Helium");
    let file_manager_ok = !hyprlayer_client::editors::open_in_file_manager_label().is_empty()
        && !hyprlayer_client::editors::reveal_in_file_manager_label().is_empty();
    let utf8_label_ok = hyprlayer_client::editors::browser_label("éabc") == "éabc (not installed)"
        && hyprlayer_client::editors::browser_label("é.app") == "é (not installed)"
        && hyprlayer_client::editors::browser_label(
            r"C:\Users\me\AppData\Local\Chromium\Application\chrome.exe",
        ) == "Chromium (not installed)"
        && hyprlayer_client::editors::browser_label(
            r"C:\Users\me\AppData\Local\imput\Helium\Application\chrome.exe",
        ) == "Helium (not installed)"
        && hyprlayer_client::editors::browser_label(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ) == "Google Chrome (not installed)";
    j.guard(
        "Helium is offered as a detected browser",
        helium_found && file_manager_ok && utf8_label_ok,
        json!({ "heliumFound": helium_found, "utf8LabelOk": utf8_label_ok }),
    );

    drop(server);
    j.finish();
}

const HOST: &str = "dev@buildbox.test";
const BARE: &str = "buildbox";
const PORTED: &str = "ssh://dev@buildbox.test:2222";
const ANY_HOST: &str = "Host *\n  ServerAliveInterval 30\n";

struct Remote {
    registry: Registry,
    home: PathBuf,
    targets: Vec<(&'static str, String)>,
    programs: Vec<(&'static str, String)>,
}

fn remote_xdg(root: &Path, launched: &Path) -> Remote {
    let (share, bin) = (root.join("share"), root.join("bin"));
    let zeditor = stub(&bin, "zeditor", launched);
    let code = stub(&bin, "code", launched);
    let cursor = stub(&bin, "cursor", launched);
    let subl = stub(&bin, "subl", launched);
    let entry = |id: &str, name: &str, exec: &Path, code: &str| {
        desktop_entry(
            &share,
            id,
            &format!("Name={name}\nExec={} {code}\n", exec.display()),
        )
        .display()
        .to_string()
    };
    let zed = entry("dev.zed.Zed", "Zed", &zeditor, "%U");
    let vscode = entry("com.microsoft.VSCode", "Visual Studio Code", &code, "%F");
    entry("cursor", "Cursor", &cursor, "%F");
    entry("sublime_text", "Sublime Text", &subl, "%F");
    Remote {
        registry: Registry {
            data_dirs: vec![share],
            path: vec![bin],
            ..Registry::default()
        },
        home: root.join("home"),
        targets: vec![("zed", zed), ("vscode", vscode)],
        programs: vec![
            ("zed", zeditor.display().to_string()),
            ("vscode", code.display().to_string()),
        ],
    }
}

fn remote_macos(root: &Path) -> Remote {
    let apps = root.join("Applications");
    let zed = bundle(&apps, "Zed", Some("dev.zed.Zed"));
    let vscode = bundle(&apps, "Visual Studio Code", Some("com.microsoft.VSCode"));
    bundle(&apps, "Cursor", Some("com.todesktop.230313mzl4w4u92"));
    bundle(&apps, "Sublime Text", Some("com.sublimetext.4"));
    Remote {
        registry: Registry {
            launch_services: false,
            app_dirs: vec![apps],
            ..Registry::default()
        },
        home: root.join("home"),
        programs: vec![
            ("zed", format!("{zed}/Contents/MacOS/cli")),
            (
                "vscode",
                format!("{vscode}/Contents/Resources/app/bin/code"),
            ),
        ],
        targets: vec![("zed", zed), ("vscode", vscode)],
    }
}

fn remote_windows(root: &Path) -> Remote {
    let apps = root.join("apps");
    let hive = root.join("registry").join("fixture.hiv");
    std::fs::create_dir_all(hive.parent().expect("a parent dir")).expect("make the hive dir");
    let app_paths = r"Software\Microsoft\Windows\CurrentVersion\App Paths";
    let uninstall = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    let code = exe(apps.join(r"Microsoft VS Code\Code.exe"));
    let zed = exe(apps.join(r"Zed\Zed.exe"));
    exe(apps.join(r"cursor\Cursor.exe"));
    let subl = exe(apps.join(r"Sublime Text\sublime_text.exe"));
    let at = |dir: &str| apps.join(dir).display().to_string();
    write_hive(
        &hive,
        &[
            (format!(r"{app_paths}\Code.exe"), "", code.clone()),
            (format!(r"{app_paths}\sublime_text.exe"), "", subl),
            (
                format!(r"{uninstall}\ZedFixture"),
                "DisplayName",
                "Zed".into(),
            ),
            (
                format!(r"{uninstall}\ZedFixture"),
                "InstallLocation",
                at("Zed"),
            ),
            (
                format!(r"{uninstall}\CursorFixture"),
                "DisplayName",
                "Cursor (User)".into(),
            ),
            (
                format!(r"{uninstall}\CursorFixture"),
                "InstallLocation",
                at("cursor"),
            ),
        ],
    );
    Remote {
        registry: Registry {
            hive: Some(hive),
            software_keys: vec![r"HIVE\Software".into()],
            ..Registry::default()
        },
        home: root.join("home"),
        programs: vec![("zed", zed.clone()), ("vscode", code.clone())],
        targets: vec![("zed", zed), ("vscode", code)],
    }
}

fn remote_fixture(sandbox: &Sandbox) -> Remote {
    let root = sandbox.root.join("remote-apps");
    let launched = root.join("launched");
    std::fs::create_dir_all(&launched).expect("make the launch log dir");
    let mut remote = if cfg!(target_os = "macos") {
        remote_macos(&root)
    } else if cfg!(windows) {
        remote_windows(&root)
    } else {
        remote_xdg(&root, &launched)
    };
    std::fs::create_dir_all(
        remote
            .home
            .join(".vscode/extensions/ms-vscode-remote.remote-ssh-0.120.0"),
    )
    .expect("install VS Code's Remote-SSH");
    std::fs::create_dir_all(
        remote
            .home
            .join(".cursor/extensions/ms-python.python-2026.1.0"),
    )
    .expect("give Cursor an extension that isn't Remote-SSH");
    remote.registry.home = Some(remote.home.clone());
    remote
}

fn fork_fixture(sandbox: &Sandbox) -> Remote {
    let root = sandbox.root.join("fork-apps");
    let launched = root.join("launched");
    std::fs::create_dir_all(&launched).expect("make the launch log dir");
    let (mut forks, windsurf, cursor) = if cfg!(target_os = "macos") {
        let forks = remote_macos(&root);
        let apps = root.join("Applications");
        let windsurf = bundle(&apps, "Windsurf", Some("com.exafunction.windsurf"));
        let cli = |app: &str, name: &str| format!("{app}/Contents/Resources/app/bin/{name}");
        let cursor = apps.join("Cursor.app").display().to_string();
        (forks, cli(&windsurf, "windsurf"), cli(&cursor, "cursor"))
    } else if cfg!(windows) {
        let mut forks = remote_windows(&root);
        let bin = root.join(r"portable\Windsurf\bin");
        exe(bin.join("windsurf.cmd"));
        let windsurf = exe(root.join(r"portable\Windsurf\Windsurf.exe"));
        forks.registry.path = vec![bin];
        let cursor = root.join(r"apps\cursor\Cursor.exe");
        (forks, windsurf, cursor.display().to_string())
    } else {
        let forks = remote_xdg(&root, &launched);
        let (share, bin) = (root.join("share"), root.join("bin"));
        let windsurf = stub(&bin, "windsurf", &launched);
        desktop_entry(
            &share,
            "windsurf",
            &format!("Name=Windsurf\nExec={} %F\n", windsurf.display()),
        );
        std::fs::remove_file(share.join("applications/com.microsoft.VSCode.desktop"))
            .expect("remove the plain VS Code");
        desktop_entry(
            &share,
            "com.visualstudio.code",
            &format!(
                "Name=VS Code\nExec={} %F\nX-Flatpak=com.visualstudio.code\n",
                bin.join("code").display()
            ),
        );
        let cursor = bin.join("cursor").display().to_string();
        (forks, windsurf.display().to_string(), cursor)
    };
    forks.programs = vec![("windsurf", windsurf), ("cursor", cursor)];
    for extension in [
        ".cursor/extensions/anysphere.remote-ssh-1.1.21",
        ".vscode/extensions/ms-python.python-2026.1.0",
        ".var/app/com.visualstudio.code/data/vscode/extensions/ms-vscode-remote.remote-ssh-0.120.0",
    ] {
        std::fs::create_dir_all(forks.home.join(extension)).expect("install an extension");
    }
    forks.registry.home = Some(forks.home.clone());
    forks
}

fn argv(command: Result<Command, String>) -> Value {
    match command {
        Ok(c) => json!({
            "program": c.get_program().to_string_lossy(),
            "args": c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>(),
            "cwd": c.get_current_dir().map(|d| d.display().to_string()),
        }),
        Err(e) => json!({ "error": e }),
    }
}

fn editor(remote: &Remote, id: &str, name: &str) -> EditorTarget {
    EditorTarget {
        id: id.into(),
        name: name.into(),
        kind: EditorKind::Editor,
        open_with: Some(lookup(&remote.targets, id).to_string()),
        icon_data_url: None,
    }
}

fn lookup<'a>(pairs: &'a [(&'static str, String)], id: &str) -> &'a str {
    pairs
        .iter()
        .find(|(i, _)| *i == id)
        .map(|(_, v)| v.as_str())
        .expect("a fixture entry")
}

fn percent_path(path: &str) -> String {
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    path.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn painted_like(dump: &Value, prefix: &str) -> Vec<String> {
    dump["painted"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .filter(|id| id.starts_with(prefix))
        .map(str::to_string)
        .collect()
}

fn effects_len(d: &Value) -> usize {
    d["effects"].as_array().map_or(0, Vec::len)
}

fn choose(shell: &mut Shell, key: &str) -> Value {
    let before = effects_len(&shell.dump());
    let row = format!("open-in:item:{key}");
    let clicked = shell.click("open-in") && {
        shell.wait(SETTLE, |d| painted(d, &row));
        shell.click(&row)
    };
    let (_, d) = shell.wait(SETTLE, |d| effects_len(d) > before);
    match clicked {
        true => d["effects"]
            .as_array()
            .and_then(|e| e.get(before).cloned())
            .unwrap_or(Value::Null),
        false => Value::Null,
    }
}

fn remote_shell(
    io: &hyprlayer_desktop::io::Io,
    sandbox: &Sandbox,
    remote: &Remote,
    name: &str,
    destination: &str,
    config: &str,
) -> Shell {
    let editors = Editors::Detect(remote.registry.clone());
    remote_shell_with(io, sandbox, editors, name, destination, config)
}

fn remote_shell_with(
    io: &hyprlayer_desktop::io::Io,
    sandbox: &Sandbox,
    editors: Editors,
    name: &str,
    destination: &str,
    config: &str,
) -> Shell {
    let ssh = relayed_ssh(sandbox, env!("CARGO_BIN_EXE_relay_ssh"), name, config);
    Shell::open_as(io, sandbox, name, |c| Config {
        target: Target::Remote(Host {
            destination: destination.into(),
            label: "Build box".into(),
        }),
        ssh: Ssh::new(ssh),
        editors,
        ..c
    })
}

fn detected(dump: &Value) -> bool {
    dump["shell"]["openIn"]["detecting"] != json!(true)
}

// WHY: only Linux launches from a desktop entry, so elsewhere this is the plain VS Code.
fn flatpak_vscode(remote: &Remote) -> EditorTarget {
    let plain = editor(remote, "vscode", "VS Code");
    let Some(share) = remote.registry.data_dirs.first() else {
        return plain;
    };
    let entry = desktop_entry(
        share,
        "com.visualstudio.code",
        "Name=VS Code\nExec=/usr/bin/flatpak run --branch=stable --command=code --file-forwarding com.visualstudio.code @@ %F @@\n",
    );
    EditorTarget {
        open_with: Some(entry.display().to_string()),
        ..plain
    }
}

fn wait_for_project(shell: &mut Shell, project: &str) -> bool {
    shell.resize(1400.0, 860.0);
    let row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &row)).0
        && shell.click(&row)
        && shell.wait(SETTLE, |d| painted(d, "open-in")).0
}

#[test]
fn gpui_open_in_remote() {
    let io = hyprlayer_desktop::io::Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_open_in_remote", &sandbox);
    let remote = remote_fixture(&sandbox);
    for (id, target) in remote.targets.iter().chain(&remote.programs) {
        j.alias(target.clone(), format!("${}", id.to_uppercase()));
    }
    let repo = sandbox.fixture_repo("remote demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let url = |dest: &str| format!("ssh://{dest}{}", percent_path(&project));

    j.step("on a remote host, Open in lists only the detected editors that open SSH remotes");
    let mut shell = remote_shell(&io, &sandbox, &remote, "remote", HOST, ANY_HOST);
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, |d| opener(&items(d), "vscode").is_some());
    let listed = items(&d);
    j.guard(
        "Zed and VS Code are listed with their registered targets",
        shown
            && ["zed", "vscode"]
                .iter()
                .all(|id| opener(&listed, id) == Some(lookup(&remote.targets, id))),
        json!({ "keys": keys(&listed) }),
    );
    j.guard(
        "Sublime, Cursor without Remote-SSH, and the file manager are not, and Copy path stays",
        keys(&listed) == ["vscode", "zed", "copy-path"],
        json!({ "keys": keys(&listed) }),
    );
    j.guard(
        "the control's tooltip names the worktree while an editor is listed",
        d["shell"]["openIn"]["tooltip"] == json!("Open remote demo in…"),
        d["shell"]["openIn"]["tooltip"].clone(),
    );

    j.step("choosing an editor launches it on the host over ssh");
    let zed = choose(&mut shell, "zed");
    let zed_ok = zed
        == json!({
            "op": "openRemote",
            "program": lookup(&remote.programs, "zed"),
            "args": [url(HOST)],
        });
    j.guard(
        "Zed gets the ssh:// URL of the worktree, and nothing opens a local path",
        zed_ok,
        verdict(zed_ok, zed),
    );
    let vscode = choose(&mut shell, "vscode");
    j.guard(
        "VS Code gets --remote ssh-remote+<destination> and the worktree path",
        vscode
            == json!({
                "op": "openRemote",
                "program": lookup(&remote.programs, "vscode"),
                "args": ["--remote", format!("ssh-remote+{HOST}"), format!("{project}/")],
            }),
        vscode,
    );
    let copied = choose(&mut shell, "copy-path");
    j.guard(
        "Copy path copies the remote path",
        copied == json!({ "op": "copy", "text": project }),
        copied,
    );
    shell.quit();

    j.step("each launch passes the destination and a path with spaces as their own arguments");
    let spaced = "/srv/my repo/#1";
    let host = SshDestination::parse(HOST).expect("a destination");
    let (zed, vscode) = (
        editor(&remote, "zed", "Zed"),
        editor(&remote, "vscode", "VS Code"),
    );
    let zed_argv = argv(launch_remote(&zed, &host, spaced));
    j.guard(
        "Zed's URL percent-encodes the path, and it runs in no local folder",
        zed_argv
            == json!({
                "program": lookup(&remote.programs, "zed"),
                "args": ["ssh://dev@buildbox.test/srv/my%20repo/%231"],
                "cwd": null,
            }),
        zed_argv,
    );
    let code_argv = argv(launch_remote(&vscode, &host, spaced));
    j.guard(
        "VS Code gets the path as one argument after the authority",
        code_argv
            == json!({
                "program": lookup(&remote.programs, "vscode"),
                "args": ["--remote", "ssh-remote+dev@buildbox.test", format!("{spaced}/")],
                "cwd": null,
            }),
        code_argv,
    );
    let refused: Vec<&str> = [
        "-oProxyCommand=true",
        "ssh://-oProxyCommand=true",
        "dev@-x",
        "a b",
    ]
    .into_iter()
    .filter(|d| SshDestination::parse(d).is_some())
    .collect();
    let option_path = argv(launch_remote(&vscode, &host, "--help"));
    j.guard(
        "a destination or path ssh or the editor would read as an option is refused",
        refused.is_empty() && option_path["error"].is_string(),
        json!({ "accepted": refused, "path": option_path }),
    );

    j.step("a destination with a port");
    let mut shell = remote_shell(&io, &sandbox, &remote, "ported", PORTED, ANY_HOST);
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, |d| opener(&items(d), "vscode").is_some());
    let listed = items(&d);
    j.guard(
        "Zed and VS Code are listed for a destination with a port that only Host * covers",
        shown && keys(&listed) == ["vscode", "zed", "copy-path"],
        json!({ "keys": keys(&listed) }),
    );
    let zed = choose(&mut shell, "zed");
    j.guard(
        "Zed's URL carries the user, host and port",
        zed["args"] == json!([url("dev@buildbox.test:2222")]),
        verdict(
            zed["args"] == json!([url("dev@buildbox.test:2222")]),
            zed.clone(),
        ),
    );
    let vscode = choose(&mut shell, "vscode");
    j.guard(
        "VS Code's authority carries the user, host and port",
        vscode["args"]
            == json!([
                "--remote",
                "ssh-remote+dev@buildbox.test:2222",
                format!("{project}/")
            ]),
        vscode["args"].clone(),
    );
    shell.quit();

    j.step("the VS Code family is listed only where Remote-SSH and ssh reach the same server");
    let (listed_ids, left_out) = (
        &["vscode", "zed", "copy-path"][..],
        &["zed", "copy-path"][..],
    );
    let included = sandbox.root.join("ssh-include");
    let own_block = included.join("config.d/box.conf");
    write(&own_block, "Host buildbox.test\n  HostName real.test\n");
    only_ours(&own_block);
    let include = |pattern: &str| format!("Include \"{}/{pattern}\"\n", included.display());
    for (name, destination, config, ids, guard) in [
        (
            "own",
            HOST,
            "Host buildbox.test\n  HostName real.test\n  Port 2200\nHost *\n  User x\n",
            listed_ids,
            "no port, and only the host's own block applies: listed",
        ),
        (
            "unnamed",
            HOST,
            "Host *.test\n  User x\n",
            listed_ids,
            "no port, and no block sets a HostName: listed",
        ),
        (
            "wildcard",
            HOST,
            "Host buildbox*\n  HostName %h.corp.test\n",
            left_out,
            "no port, and a wildcard block sets the HostName: left out",
        ),
        (
            "overlap",
            HOST,
            "Host buildbox.test\n  HostName a.test\nHost *.test\n  HostName b.test\n",
            left_out,
            "no port, and a second block sets another HostName: left out",
        ),
        (
            "user",
            HOST,
            "Host dev*\n  HostName %h.corp.test\n",
            left_out,
            "no port, and a block matches the user name: left out",
        ),
        (
            "every",
            HOST,
            "Host *\n  HostName %h\n",
            left_out,
            "no port, and Host * sets the HostName: left out",
        ),
        (
            "same-port",
            PORTED,
            "Host buildbox.test\n  HostName buildbox.test\n  Port 2222\n",
            listed_ids,
            "a port, and the host's own block has the same one: listed",
        ),
        (
            "named",
            PORTED,
            "Host buildbox.test\n  HostName buildbox.test\n",
            left_out,
            "a port, and the host's own block has another: left out",
        ),
        (
            "renamed",
            PORTED,
            "Host *\n  HostName gateway.test\n",
            left_out,
            "a port, and Host * sets the HostName: left out",
        ),
        (
            "match",
            PORTED,
            "Match host buildbox.test\n  HostName buildbox.test\n  Port 2200\n",
            left_out,
            "a port, and a Match block sets the HostName: left out",
        ),
        (
            "negated",
            PORTED,
            "Host * !buildbox.test\n  HostName %h\n",
            left_out,
            "a port, and a block ssh skips sets the HostName: left out",
        ),
        (
            "keyed",
            PORTED,
            "Host buildbox.test\n  User x\n  Port 2200\nHost *.test\n  Port 2300\n",
            listed_ids,
            "a port, and the blocks that apply set no HostName: listed",
        ),
        (
            "keyed-own",
            HOST,
            "Host *.test\n  Port 2200\nHost buildbox.test\n  HostName real.test\n",
            listed_ids,
            "no port, and a wildcard without a HostName joins the host's own block: listed",
        ),
        (
            "keyed-other-port",
            PORTED,
            "Host *.test\n  Port 2200\nHost buildbox.test\n  HostName real.test\n  Port 2222\n",
            left_out,
            "a port, and a block without a HostName sets another beside the host's own: left out",
        ),
        (
            "bare",
            BARE,
            "Host buildbox*\n  HostName %h.corp.test\n",
            listed_ids,
            "a bare name, and a wildcard block sets the HostName: listed",
        ),
        (
            "bare-skipped",
            BARE,
            "Host buildbox* !buildbox\n  HostName %h.corp.test\n",
            left_out,
            "a bare name, and a block that skips only it sets the HostName: left out",
        ),
        (
            "bare-match",
            BARE,
            "Match host laptop\n  HostName laptop.test\n",
            left_out,
            "a bare name, and a Match block for another host sets a HostName: left out",
        ),
        (
            "many",
            HOST,
            &format!(
                "Host buildbox.test\n  HostName real.test\n{}",
                "Host *.test\n  User x\n".repeat(12)
            ),
            listed_ids,
            "no port, and ssh logs many blocks beside the host's own: listed",
        ),
        (
            "include",
            HOST,
            &include("config.d/*"),
            listed_ids,
            "no port, and an Include of plain names and * holds the host's own block: listed",
        ),
        (
            "include-braces",
            PORTED,
            &include("config.d/{box,other}.conf"),
            left_out,
            "a port, and an Include has braces, which only Remote-SSH expands: left out",
        ),
        (
            "include-deep",
            PORTED,
            &include("config.d/**/box.conf"),
            left_out,
            "a port, and an Include has **, which only Remote-SSH expands: left out",
        ),
        (
            "include-missing-folder",
            PORTED,
            &include("missing/../config.d/box.conf"),
            left_out,
            "a port, and an Include through a missing folder holds a HostName: left out",
        ),
        (
            "canonical",
            BARE,
            "CanonicalizeHostname yes\nCanonicalDomains localhost\n",
            listed_ids,
            "a bare name, and ssh completes it from CanonicalDomains: listed",
        ),
        (
            "quoted",
            HOST,
            "\"Host\" buildbox.test\n  HostName real.test\n  User x\n",
            left_out,
            "no port, and the host's own block has a quoted Host, which Remote-SSH skips: left out",
        ),
        (
            "carriage-return",
            HOST,
            "# was \"a\rIdentityFile \"b\nHost buildbox.test\n  User x\n",
            left_out,
            "a comment holds a lone carriage return, where Remote-SSH ends the line: left out",
        ),
        (
            "backslash",
            HOST,
            "Host buildbox.test\n  IdentityFile C:\\keys\\\n",
            left_out,
            "a value ends in a backslash, which Remote-SSH can't read: left out",
        ),
        (
            "silent",
            HOST,
            "# loses the log\n",
            left_out,
            "ssh's trace is lost: left out",
        ),
    ] {
        let mut shell = remote_shell(&io, &sandbox, &remote, name, destination, config);
        let shown = wait_for_project(&mut shell, &project);
        let (_, d) = shell.wait(SETTLE, |d| {
            detected(d) && opener(&items(d), "zed").is_some()
        });
        let listed = items(&d);
        j.guard(
            guard,
            shown && keys(&listed) == ids,
            json!({ "keys": keys(&listed) }),
        );
        let zed = choose(&mut shell, "zed");
        let zed_ok = zed["args"] == json!([url(destination.trim_start_matches("ssh://"))]);
        j.guard(
            &format!("Zed keeps the destination ({name})"),
            zed_ok,
            verdict(zed_ok, zed),
        );
        shell.quit();
    }

    j.step("a + in the user name");
    let mut shell = remote_shell(
        &io,
        &sandbox,
        &remote,
        "plus",
        "a+b@buildbox.test",
        ANY_HOST,
    );
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, |d| {
        detected(d) && opener(&items(d), "zed").is_some()
    });
    let listed = items(&d);
    j.guard(
        "only Zed is listed for it",
        shown && keys(&listed) == left_out,
        json!({ "keys": keys(&listed) }),
    );
    shell.quit();

    j.step("a user name with an @, or one a URL encodes");
    for (name, destination, sent, ids, guard) in [
        (
            "at",
            "a@b@buildbox.test",
            "a%40b@buildbox.test",
            listed_ids,
            "Zed and VS Code are listed for a plain destination",
        ),
        (
            "at-url",
            "ssh://a%40b@buildbox.test",
            "a%40b@buildbox.test",
            listed_ids,
            "and for a URL that encodes it",
        ),
        (
            "space-url",
            "ssh://a+b@buildbox.test",
            "a%20b@buildbox.test",
            left_out,
            "only Zed is listed for a URL's +, which ssh reads as a space",
        ),
    ] {
        let mut shell = remote_shell(&io, &sandbox, &remote, name, destination, ANY_HOST);
        let shown = wait_for_project(&mut shell, &project);
        let (_, d) = shell.wait(SETTLE, detected);
        let listed = items(&d);
        j.guard(
            guard,
            shown && keys(&listed) == ids,
            json!({ "keys": keys(&listed) }),
        );
        let zed = match opener(&listed, "zed") {
            Some(_) => choose(&mut shell, "zed"),
            None => Value::Null,
        };
        let zed_ok = zed["args"] == json!([url(sent)]);
        j.guard(
            &format!("Zed gets the user ssh logs in as ({name})"),
            zed_ok,
            verdict(zed_ok, zed["args"].clone()),
        );
        shell.quit();
    }

    let forks = fork_fixture(&sandbox);
    j.step("an upper-case letter, which an editor loses when it restores a window");
    for (name, remote, destination, sent, ids) in [
        (
            "case-host",
            &remote,
            "dev@BuildBox.test",
            r#"{"hostName":"BuildBox.test","user":"dev"}"#,
            &["vscode"][..],
        ),
        (
            "case-realm",
            &remote,
            "alice@EXAMPLE.COM@buildbox.test",
            r#"{"hostName":"buildbox.test","user":"alice@EXAMPLE.COM"}"#,
            &["vscode"],
        ),
        (
            "case-forks",
            &forks,
            "BuildBox",
            r#"{"hostName":"BuildBox"}"#,
            &["cursor", "windsurf"],
        ),
    ] {
        let mut shell = remote_shell(
            &io,
            &sandbox,
            remote,
            name,
            destination,
            "Host BuildBox* buildbox.test\n  User x\n",
        );
        let shown = wait_for_project(&mut shell, &project);
        shell.wait(SETTLE, detected);
        let hex: String = sent.bytes().map(|b| format!("{b:02x}")).collect();
        for id in ids {
            let args = choose(&mut shell, id)["args"].clone();
            let kept = shown && args[1] == json!(format!("ssh-remote+{hex}"));
            j.guard(
                &format!("{id} gets {destination} in a form without case"),
                kept,
                verdict(kept, args),
            );
        }
        shell.quit();
    }

    j.step("an Include that matches a folder");
    // WHY: Windows' ssh refuses an Include that matches a folder. ssh reads this value as one
    // missing path, and Cursor and Windsurf as two.
    let folder = include(&format!("none,{}/*", included.display()));
    let block = "Host buildbox.test\n  HostName real.test\n";
    for (name, config, ids, guard) in [
        (
            "folder-above",
            format!("{folder}{block}"),
            &["cursor", "zed", "copy-path"][..],
            "above the first Host, where Windsurf follows it and hangs: Windsurf is left out",
        ),
        (
            "folder-below",
            format!("{block}{folder}"),
            &["cursor", "windsurf", "zed", "copy-path"],
            "below a Host, where Windsurf doesn't follow it: Windsurf is listed",
        ),
    ] {
        let mut shell = remote_shell(&io, &sandbox, &forks, name, PORTED, &config);
        let shown = wait_for_project(&mut shell, &project);
        let (_, d) = shell.wait(SETTLE, detected);
        let listed = items(&d);
        j.guard(
            guard,
            shown && keys(&listed) == ids,
            json!({ "keys": keys(&listed) }),
        );
        shell.quit();
    }

    j.step("Cursor and Windsurf with their own Remote-SSH, and a Flatpak VS Code");
    let relay = sandbox.root.join("relay-ssh/forks");
    let (ours, notes) = (
        relay.join(format!("ssh-config-{}.log", "0a".repeat(16))),
        relay.join("ssh-config-notes.txt"),
    );
    for file in [&ours, &notes] {
        write(file, "");
        std::fs::File::options()
            .write(true)
            .open(file)
            .and_then(|f| f.set_modified(std::time::SystemTime::now() - Duration::from_secs(120)))
            .expect("age the file");
    }
    let mut shell = remote_shell(
        &io,
        &sandbox,
        &forks,
        "forks",
        PORTED,
        "Host buildbox.test\n  HostName real.test\n",
    );
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, detected);
    let listed = items(&d);
    j.guard(
        "a port, and the host's own block sets a HostName: both are listed, VS Code isn't",
        shown && keys(&listed) == ["cursor", "windsurf", "zed", "copy-path"],
        json!({ "keys": keys(&listed) }),
    );
    let sent = json!([
        "--remote",
        "ssh-remote+dev@buildbox.test:2222",
        format!("{project}/")
    ]);
    for id in ["cursor", "windsurf"] {
        let chosen = match opener(&listed, id) {
            Some(_) => choose(&mut shell, id),
            None => Value::Null,
        };
        let ok = chosen["args"] == sent && chosen["program"] == json!(lookup(&forks.programs, id));
        j.guard(
            &format!("{id} runs its own program with the user, host and port"),
            ok,
            verdict(ok, chosen),
        );
    }
    j.guard(
        "resolving the host removes an old log of ours and no other old file",
        !ours.exists() && notes.exists(),
        json!({ "log": ours.exists(), "notes": notes.exists() }),
    );
    shell.quit();
    let detected_forks = detect_remote(&forks.registry);
    let vscode = detected_forks.iter().any(|t| t.id == "vscode");
    let flatpak = !forks.registry.data_dirs.is_empty();
    j.guard(
        "VS Code without Remote-SSH isn't detected, unless it is a Flatpak that has it in its own folder",
        vscode == flatpak,
        verdict(vscode == flatpak, json!({ "vscode": vscode })),
    );
    let windsurf = detected_forks
        .iter()
        .find(|t| t.id == "windsurf")
        .map_or(Value::Null, |t| argv(launch_remote(t, &host, "/srv/a\nb")));
    let windsurf_ok = windsurf["program"] == json!(lookup(&forks.programs, "windsurf"))
        && windsurf["args"][2] == json!("/srv/a\nb/");
    j.guard(
        "a Windsurf found by its script on PATH runs its program, which takes a path with a newline",
        windsurf_ok,
        verdict(windsurf_ok, windsurf),
    );

    j.step("while ssh hasn't answered");
    let hold = |name: &str| {
        let hold = sandbox.root.join("relay-ssh").join(name).join("hold");
        write(&hold, "");
        hold
    };
    let held = hold("slow");
    let mut shell = remote_shell(&io, &sandbox, &remote, "slow", PORTED, ANY_HOST);
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, |d| opener(&items(d), "zed").is_some());
    let early = items(&d);
    j.guard(
        "Zed is listed without waiting, and VS Code isn't yet",
        shown && held.exists() && keys(&early) == left_out,
        json!({ "keys": keys(&early) }),
    );
    std::fs::remove_file(&held).expect("let ssh answer");
    let (_, d) = shell.wait(SETTLE, |d| opener(&items(d), "vscode").is_some());
    j.guard(
        "VS Code joins once ssh answers",
        keys(&items(&d)) == listed_ids,
        json!({ "keys": keys(&items(&d)) }),
    );
    shell.quit();
    let held = hold("slow-none");
    let alone = Editors::Fixed(vec![editor(&remote, "vscode", "VS Code")]);
    let mut shell = remote_shell_with(
        &io,
        &sandbox,
        alone,
        "slow-none",
        PORTED,
        "Host *\n  HostName %h\n",
    );
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, |d| d["shell"]["openIn"]["tooltip"].is_string());
    let early = d["shell"]["openIn"]["tooltip"].clone();
    j.guard(
        "the tooltip doesn't say there are none before detection ends",
        shown && held.exists() && early == json!("Open remote demo in…"),
        early,
    );
    std::fs::remove_file(&held).expect("let ssh answer");
    let none = json!("No editors with remote support were detected");
    let (_, d) = shell.wait(SETTLE, |d| d["shell"]["openIn"]["tooltip"] == none);
    let late = d["shell"]["openIn"]["tooltip"].clone();
    j.guard("and says so once it has", late == none, late);
    shell.quit();

    j.step("VS Code's arguments");
    let dotted = argv(launch_remote(
        &editor(&remote, "vscode", "VS Code"),
        &host,
        "/srv/next.js",
    ));
    let folder = json!(["--remote", "ssh-remote+dev@buildbox.test", "/srv/next.js/"]);
    j.guard(
        "a folder with a dot in its name ends in a slash, so it isn't opened as a file",
        dotted["args"] == folder,
        dotted["args"].clone(),
    );
    let flatpak = argv(launch_remote(
        &flatpak_vscode(&remote),
        &host,
        "/srv/next.js",
    ));
    let args = flatpak["args"].as_array().cloned().unwrap_or_default();
    let ends_clean = folder.as_array().is_some_and(|f| args.ends_with(f))
        && !args
            .iter()
            .any(|a| a.as_str().is_some_and(|a| a.starts_with("@@")));
    j.guard(
        "a Flatpak VS Code gets them outside the @@ file markers",
        ends_clean,
        verdict(ends_clean, flatpak),
    );

    j.step("an IPv6 host");
    let mut shell = remote_shell(&io, &sandbox, &remote, "ipv6", "dev@fd00::7", ANY_HOST);
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, |d| {
        detected(d) && opener(&items(d), "zed").is_some()
    });
    let listed = items(&d);
    j.guard(
        "only Zed is listed",
        shown && keys(&listed) == ["zed", "copy-path"],
        json!({ "keys": keys(&listed) }),
    );
    shell.quit();
    let v6 = SshDestination::parse("ssh://dev@[fd00::7]:2222").expect("a destination");
    let refused = argv(launch_remote(
        &editor(&remote, "vscode", "VS Code"),
        &v6,
        spaced,
    ));
    j.guard(
        "VS Code isn't launched at one with a port either",
        refused["error"].is_string(),
        refused,
    );

    j.step("a destination ssh would read as an option");
    let mut shell = remote_shell(
        &io,
        &sandbox,
        &remote,
        "option",
        "-oProxyCommand=true",
        ANY_HOST,
    );
    let shown = wait_for_project(&mut shell, &project);
    let (_, d) = shell.wait(SETTLE, |d| {
        detected(d) && d["shell"]["openIn"]["tooltip"].is_string()
    });
    let listed = items(&d);
    shell.hover("open-in");
    shell.advance_clock(Duration::from_millis(700));
    let tooltips = painted_like(&shell.dump(), "tooltip:");
    j.guard(
        "nothing but Copy path is listed, with no note line in the menu",
        shown
            && keys(&listed) == ["copy-path"]
            && d["shell"]["openIn"].get("note").is_none()
            && !painted(&d, "open-in:note"),
        json!({ "keys": keys(&listed) }),
    );
    j.guard(
        "hovering Open in says no editor with remote support was detected",
        tooltips == ["tooltip:No editors with remote support were detected"],
        json!({ "tooltips": tooltips }),
    );
    shell.quit();

    drop(server);
    j.finish();
}
