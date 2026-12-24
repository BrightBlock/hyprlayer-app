use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use hyprlayer_client::editors::{Registry, launch};
use hyprlayer_desktop::config::{Config, Editors};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};

const SETTLE: Duration = Duration::from_secs(30);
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
    let fork = exe(apps.join(r"Helium\Application\chrome.exe"));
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

fn verdict(ok: bool, got: Value) -> Value {
    if ok { json!("as registered") } else { got }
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

    j.step("Settings' Browser card offers the registered browsers");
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

    shell.quit();
    drop(server);
    j.finish();
}
