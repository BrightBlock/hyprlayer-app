//! The desktop's own updates under Settings › General: a build running 0.10.0-rc.1 against a
//! loopback site whose stable `latest.json` is 0.9.4 and whose `rc.json` is 0.10.0-rc.2. Stable
//! offers nothing and says why, the rc channel offers rc.2, and going back to stable keeps the rc.
//! A deb install gets the exact command to run, and an AUR install shows its package as the
//! channel. Needs `--features gpui`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyprlayer_client::update::{self, InstallSource, ReleaseChannel, UpdateConfig};
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{page, painted, Shell};
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

const SETTLE: Duration = Duration::from_secs(30);
const RUNNING: &str = "0.10.0-rc.1";
const CHANNEL_FILE: &str = "native-release-channel.json";

/// Requests per path, so a scenario can say which manifests a channel read.
type Served = Arc<Mutex<BTreeMap<String, usize>>>;

fn manifest(base: &str, version: &str) -> String {
    let asset = |name: String, signed: bool| {
        let url = format!("{base}assets/{name}");
        match signed {
            true => json!({ "url": url, "signature": "dW50cnVzdGVk" }),
            false => json!({ "url": url }),
        }
    };
    json!({
        "version": version,
        "notes": format!("What changed in {version}."),
        "pub_date": "2026-12-03T00:00:00Z",
        "platforms": {
            "darwin-aarch64": asset(format!("hyprlayer-desktop_{version}_aarch64.app.tar.gz"), true),
            "windows-x86_64": asset(format!("hyprlayer-desktop_{version}_x64-setup.exe"), true),
            "linux-x86_64-deb": asset(format!("hyprlayer-desktop_{version}_amd64.deb"), false),
            "linux-x86_64-rpm": asset(format!("hyprlayer-desktop-{version}.x86_64.rpm"), false),
        },
    })
    .to_string()
}

/// The site's `updates/` folder; its base ends in `/`, as the updater joins file names onto it.
async fn site() -> (String, Served) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the update site");
    let base = format!(
        "http://{}/updates/",
        listener.local_addr().expect("site address")
    );
    let served = Served::default();
    let routes: BTreeMap<&str, String> = [
        ("/updates/latest.json", manifest(&base, "0.9.4")),
        ("/updates/rc.json", manifest(&base, "0.10.0-rc.2")),
    ]
    .into();
    let (routes, counts) = (Arc::new(routes), served.clone());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (routes, counts) = (routes.clone(), counts.clone());
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let read = stream.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..read]);
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                *counts.lock().unwrap().entry(path.clone()).or_default() += 1;
                let response = match routes.get(path.as_str()) {
                    Some(body) => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string(),
                };
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (base, served)
}

fn reads(served: &Served, file: &str) -> usize {
    served
        .lock()
        .unwrap()
        .get(&format!("/updates/{file}"))
        .copied()
        .unwrap_or(0)
}

/// The profile runs 0.10.0-rc.1, installed as `source`, against the loopback site.
fn installed(base: &str, source: InstallSource) -> impl FnOnce(Config) -> Config {
    let base = update::parse_base(base).expect("a loopback base");
    let current = RUNNING.parse().expect("semver");
    move |c| Config {
        updates: UpdateConfig {
            base,
            ..UpdateConfig::new(current, Some(source))
        },
        ..c
    }
}

fn updates(d: &Value) -> &Value {
    &d["updates"]
}

fn card(d: &Value) -> &Value {
    &d["shell"]["settings"]["page"]["updates"]
}

fn checked(d: &Value, channel: &str) -> bool {
    let u = updates(d);
    u["channel"] == json!(channel)
        && u["checking"] == json!(false)
        && u["lastCheck"]["channel"] == json!(channel)
        && u["lastCheck"]["ok"] == json!(true)
}

/// The channel file once its save on the io thread has caught up with `want`.
fn channel_file(shell: &Shell, want: &str) -> Value {
    let read = || {
        std::fs::read_to_string(shell.config_dir.join(CHANNEL_FILE))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .unwrap_or(Value::Null)
    };
    (0..100)
        .find_map(|_| {
            Some(read())
                .filter(|v| v["channel"] == json!(want))
                .or_else(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    None
                })
        })
        .unwrap_or_else(read)
}

/// The settings chord's All settings, as a user reaches General.
fn open_settings(shell: &mut Shell) -> bool {
    let (_, handled) = shell.chord("nav.settings");
    let link = "quick-settings:link:all-settings";
    let (shown, _) = shell.wait(SETTLE, |d| painted(d, link));
    let clicked = handled && shown && shell.click(link);
    let (open, _) = shell.wait(SETTLE, |d| {
        page(d) == "settings" && painted(d, "settings:updates")
    });
    clicked && open
}

#[test]
fn gpui_updates() {
    let io = Io::start();
    let sandbox = Sandbox::with_bundle_status(env!("CARGO_BIN_EXE_cli_bundle_status"));
    let mut j = Journey::new("gpui_updates", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let (base, served) = io.handle().block_on(site());
    j.alias(base.clone(), "$SITE/");
    let ahead = format!(
        "Stable is 0.9.4. You’ll move to stable at the first stable release above {RUNNING}. Nothing was uninstalled."
    );

    j.step("on stable, running a release candidate ahead of stable offers nothing and says why");
    let mut shell = Shell::open_as(
        &io,
        &sandbox,
        "app",
        installed(&base, InstallSource::MacApp),
    );
    let (done, d) = shell.wait(SETTLE, |d| checked(d, "stable"));
    j.guard(
        "the launch check reads latest.json only and finds nothing newer",
        done && updates(&d)["offer"].is_null()
            && updates(&d)["latestStable"] == json!("0.9.4")
            && reads(&served, "latest.json") == 1
            && reads(&served, "rc.json") == 0,
        json!({ "offer": updates(&d)["offer"], "latestStable": updates(&d)["latestStable"] }),
    );
    let opened = open_settings(&mut shell);
    let d = shell.dump();
    j.guard(
        "General's Updates card says what is running, that it is up to date, and why stable waits",
        opened
            && card(&d)["running"] == json!(format!("Running {RUNNING} (release candidate)"))
            && card(&d)["status"] == json!("Up to date")
            && card(&d)["ahead"] == json!(ahead)
            && painted(&d, "settings:updates:ahead")
            && painted(&d, "settings:updates:channel:stable")
            && !painted(&d, "settings:updates:offer"),
        json!({ "card": card(&d) }),
    );

    j.step("switching to the release candidate channel saves it and offers rc.2");
    let clicked = shell.click("settings:updates:channel:rc");
    let (offered, d) = shell.wait(SETTLE, |d| {
        checked(d, "rc") && updates(d)["offer"]["version"] == json!("0.10.0-rc.2")
    });
    let file = channel_file(&shell, "rc");
    j.guard(
        "the channel is saved for this device",
        clicked && file == json!({ "channel": "rc" }),
        json!({ "file": file }),
    );
    j.guard(
        "rc.2 is offered as an update that installs itself, with its notes",
        offered
            && updates(&d)["offer"]["action"]["kind"] == json!("selfUpdate")
            && updates(&d)["offer"]["notes"] == json!("What changed in 0.10.0-rc.2.")
            && card(&d)["status"] == json!("0.10.0-rc.2 available")
            && card(&d)["ahead"].is_null()
            && painted(&d, "settings:updates:offer")
            && painted(&d, "settings:updates:install"),
        json!({ "offer": updates(&d)["offer"], "status": card(&d)["status"] }),
    );
    j.guard(
        "the rc channel read both manifests",
        reads(&served, "rc.json") == 1 && reads(&served, "latest.json") == 2,
        json!({ "rc": reads(&served, "rc.json"), "latest": reads(&served, "latest.json") }),
    );
    j.guard(
        "a toast announces it once",
        d["shell"]["toast"]["message"] == json!("Hyprlayer 0.10.0-rc.2 is available")
            && d["shell"]["toast"]["action"] == json!("Open Settings")
            && updates(&d)["announced"] == json!("0.10.0-rc.2"),
        json!({ "toast": d["shell"]["toast"] }),
    );
    shell.click("toast:dismiss");

    j.step("back on stable there is no offer, and the release candidate stays installed");
    let clicked = shell.click("settings:updates:channel:stable");
    let (back, d) = shell.wait(SETTLE, |d| checked(d, "stable"));
    let file = channel_file(&shell, "stable");
    j.guard(
        "no offer, the ahead text again, and nothing downgraded",
        clicked
            && back
            && updates(&d)["offer"].is_null()
            && updates(&d)["running"] == json!(RUNNING)
            && card(&d)["ahead"] == json!(ahead)
            && file == json!({ "channel": "stable" }),
        json!({ "card": card(&d), "file": file }),
    );

    j.step("a relaunch keeps the channel and does not announce rc.2 again");
    shell.click("settings:updates:channel:rc");
    let (rc, _) = shell.wait(SETTLE, |d| checked(d, "rc"));
    let saved = channel_file(&shell, "rc") == json!({ "channel": "rc" });
    let mut shell = shell.reopen_as(
        &io,
        &sandbox,
        "app",
        installed(&base, InstallSource::MacApp),
    );
    let (relaunched, d) = shell.wait(SETTLE, |d| {
        checked(d, "rc") && !updates(d)["offer"].is_null()
    });
    j.guard(
        "the saved channel is read back, rc.2 is offered, and no toast shows",
        rc && saved
            && relaunched
            && updates(&d)["offer"]["version"] == json!("0.10.0-rc.2")
            && d["shell"]["toast"].is_null(),
        json!({ "toast": d["shell"]["toast"], "announced": updates(&d)["announced"] }),
    );
    shell.quit();

    j.step("a deb install gets the exact command for its package manager");
    let deb = installed(&base, InstallSource::Deb);
    let mut shell = Shell::open_as(&io, &sandbox, "deb", |c| {
        update::channel::save(&c.paths.config, ReleaseChannel::Rc).expect("save the channel");
        deb(c)
    });
    let (offered, _) = shell.wait(SETTLE, |d| {
        checked(d, "rc") && !updates(d)["offer"].is_null()
    });
    let opened = open_settings(&mut shell);
    let d = shell.dump();
    let line = format!(
        "curl -fLO {base}assets/hyprlayer-desktop_0.10.0-rc.2_amd64.deb && sudo apt install ./hyprlayer-desktop_0.10.0-rc.2_amd64.deb"
    );
    j.guard(
        "the offer is the curl and apt line, shown with Copy and no Update & restart",
        offered
            && opened
            && updates(&d)["offer"]["action"]["kind"] == json!("command")
            && updates(&d)["offer"]["action"]["line"] == json!(line)
            && painted(&d, "settings:updates:command")
            && painted(&d, "settings:updates:command:copy")
            && !painted(&d, "settings:updates:install"),
        json!({ "action": updates(&d)["offer"]["action"] }),
    );
    shell.quit();

    j.step("an AUR release candidate install shows its package as the channel");
    let mut shell = Shell::open_as(&io, &sandbox, "aur", installed(&base, InstallSource::AurRc));
    let (offered, _) = shell.wait(SETTLE, |d| {
        checked(d, "rc") && !updates(d)["offer"].is_null()
    });
    let opened = open_settings(&mut shell);
    let d = shell.dump();
    j.guard(
        "no picker; the package and the line that switches to stable instead",
        offered
            && opened
            && updates(&d)["picksChannel"] == json!(false)
            && card(&d)["package"]
                == json!({ "name": "hyprlayer-desktop-rc-bin", "switch": "paru -S hyprlayer-desktop-bin" })
            && painted(&d, "settings:updates:switch")
            && !painted(&d, "settings:updates:channel:rc"),
        json!({ "package": card(&d)["package"] }),
    );
    j.guard(
        "the update itself is paru -Syu",
        updates(&d)["offer"]["action"]["line"] == json!("paru -Syu"),
        json!({ "action": updates(&d)["offer"]["action"] }),
    );
    shell.quit();

    drop(server);
    j.finish();
}
