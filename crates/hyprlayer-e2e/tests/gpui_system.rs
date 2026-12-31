//! The GPUI desktop's system surfaces on the effects recorder, and the toast they share: the Full
//! Disk Access notice (`FullDiskAccessNotice`), Copy diagnostics and Reveal logs
//! (`lib/diagnostics.ts`, the Help menu, Settings → About) and Send test
//! (`NotificationsSettings`). Needs `--features gpui`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use hyprlayer_client::server_version::SERVER_VERSION;
use hyprlayer_core::settings::AppSettings;
use hyprlayer_core::system::FullDiskAccess;
use hyprlayer_desktop::config::{Config, DiskAccess};
use hyprlayer_desktop::effects::{self, Op};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::toast::{After, Toast, Tone};
use hyprlayer_e2e::desktop::{Shell, mac, painted};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json};
use hyprlayer_server::client::RpcClient;
use hyprlayer_ui::track::Tracker;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);

const FDA_TITLE: &str = "Full Disk Access needed";
const FDA_BODY: &str = "Add Hyprlayer in Settings and restart to stop the repeated “access data from other apps” prompts. If it looks enabled, remove and re-add it.";
const FDA_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
const COPIED: &str = "Diagnostics copied";
const COPIED_BODY: &str = "Home paths are masked; review it before sharing.";
const TEST_TITLE: &str = "Hyprlayer test notification";
const TEST_BODY: &str = "If you see this, notifications are wired up correctly.";
/// `showUpdateToast` and `useReviewDelivery`'s copy.
const UPDATE: &str = "Update available";
const RESTART: &str = "Restart to update";
const UPDATING: &str = "Updating…";
const SENT: &str = "2 comments sent to Claude";

fn toast(d: &Value) -> &Value {
    &d["shell"]["toast"]
}

fn titled(d: &Value, title: &str) -> bool {
    toast(d)["message"] == json!(title) && painted(d, "toast")
}

fn effects_of(d: &Value) -> Vec<Value> {
    d["effects"].as_array().cloned().unwrap_or_default()
}

fn last(d: &Value) -> Value {
    effects_of(d).last().cloned().unwrap_or(Value::Null)
}

fn count(d: &Value, op: &str) -> usize {
    effects_of(d)
        .iter()
        .filter(|e| e["op"] == json!(op))
        .count()
}

/// The toast without its countdown, which the golden can't pin.
fn face(d: &Value) -> Value {
    let t = toast(d);
    json!({
        "message": t["message"],
        "bad": t["bad"],
        "body": t["body"],
        "tone": t["tone"],
        "action": t["action"],
        "sticky": t["left"].is_null(),
    })
}

async fn settings(j: &mut Journey, client: &RpcClient) -> AppSettings {
    let raw = j
        .call(client, Request::GetAppSettings {})
        .await
        .expect("get_app_settings");
    serde_json::from_value(raw).expect("decode the settings")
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

/// Polls an independent client until the dismissed flag reads `want`.
fn dismissed_reads(
    io: &Io,
    j: &mut Journey,
    client: &RpcClient,
    shell: &mut Shell,
    want: bool,
) -> bool {
    let deadline = std::time::Instant::now() + SETTLE;
    loop {
        let read = io.handle().block_on(settings(j, client));
        if read.full_disk_access_notice_dismissed == want {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        shell.wait(Duration::from_millis(200), |_| false);
    }
}

#[test]
fn gpui_system() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let mut j = Journey::new("gpui_system", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    // With no claude, the cut desktop leaving would stop the server unless this client stays announced.
    io.handle()
        .block_on(client.announce_client("e2e".into(), "e2e".into(), vec![]))
        .expect("announce_client");
    let mut shell = Shell::open_as(&io, &sandbox, "denied", |c| Config {
        disk_access: DiskAccess::Fixed(FullDiskAccess::Denied),
        ..c
    });

    j.step("denied access shows the Full Disk Access notice");
    let (noticed, d) = shell.wait(SETTLE, |d| titled(d, FDA_TITLE));
    j.guard(
        "a sticky warn toast with the expected copy and its Open Settings… action",
        noticed
            && toast(&d)["tone"] == json!("warn")
            && toast(&d)["body"] == json!(FDA_BODY)
            && toast(&d)["action"] == json!("Open Settings…")
            && toast(&d)["left"].is_null()
            && painted(&d, "toast:action")
            && painted(&d, "toast:dismiss"),
        face(&d),
    );

    j.step("its action opens System Settings and leaves the notice up");
    // Some window height puts the action over one of Keyboard's Edit buttons, which a click must
    // not reach.
    let keyboard = section(&mut shell, "keyboard");
    let covered = (0..60).any(|step| {
        shell.resize(1180., 600. + step as f32 * 4.);
        shell.cx.read(|cx| {
            Tracker::find(cx, "toast:action").is_some_and(|action| {
                Tracker::ids(cx).iter().any(|(id, under)| {
                    id.starts_with("settings:keyboard:")
                        && id.ends_with(":edit")
                        && under.contains(&action.center())
                })
            })
        })
    });
    shell.click("toast:action");
    let (opened, d) = shell.wait(PAINT, |d| last(d)["op"] == json!("openUrl"));
    j.guard(
        "the recorder holds the Full Disk Access pane's URL and the toast stays",
        opened && last(&d) == json!({ "op": "openUrl", "url": FDA_URL }) && titled(&d, FDA_TITLE),
        json!({ "effect": last(&d), "toast": toast(&d)["message"] }),
    );
    let recording = &d["shell"]["settings"]["page"]["recording"];
    j.guard(
        "the toast takes the click: the Edit button under its action doesn't start recording",
        keyboard && covered && recording.is_null(),
        json!({ "covered": covered, "recording": recording }),
    );
    shell.resize(1920., 1080.);

    j.step("dismissing it saves the flag");
    shell.click("toast:dismiss");
    let (gone, d) = shell.wait(PAINT, |d| toast(d).is_null() && !painted(d, "toast"));
    let saved = dismissed_reads(&io, &mut j, &client, &mut shell, true);
    j.guard(
        "the toast closes and an independent client reads the notice dismissed",
        gone && saved,
        json!({ "toast": toast(&d), "dismissed": saved }),
    );

    j.step("Copy diagnostics copies a report with the versions, then toasts");
    let about = section(&mut shell, "about");
    let before = count(&shell.dump(), "copy");
    shell.click("settings:about:copy-diagnostics");
    let (copied, d) = shell.wait(SETTLE, |d| {
        count(d, "copy") == before + 1 && titled(d, COPIED)
    });
    let report = last(&d)["text"].as_str().unwrap_or_default().to_string();
    let release = client
        .server_semver()
        .map(str::to_string)
        .unwrap_or_default();
    let facts = json!({
        "app": report.starts_with("Hyprlayer "),
        "protocol": report.contains(&format!(", protocol {},", hyprlayer_proto::PROTOCOL_VERSION)),
        "ships": report.contains(&format!("ships server {SERVER_VERSION} ")),
        "server": report.contains(&format!(", Connected, version {release}, ")),
        "clientLog": report.contains("hyprlayer-native.log =="),
        "serverLogs": report.contains("\n== server ==\n"),
    });
    j.guard(
        "the report names the app, the protocol, the bundled and the connected server, and both logs",
        about && copied && facts.as_object().is_some_and(|f| f.values().all(|v| v == &json!(true))),
        facts,
    );
    j.guard(
        "the ok toast confirms success and counts down from 5",
        toast(&d)["tone"] == json!("ok")
            && toast(&d)["body"] == json!(COPIED_BODY)
            && toast(&d)["left"] == json!(5),
        face(&d),
    );

    j.step("a plain toast counts down and hides itself");
    let (counted, _) = shell.wait(PAINT, |d| toast(d)["left"] == json!(3));
    let (hidden, d) = shell.wait(PAINT, |d| toast(d).is_null() && !painted(d, "toast"));
    j.guard(
        "it reads 3 on the way and is gone after five seconds",
        counted && hidden,
        json!({ "counted": counted, "toast": toast(&d) }),
    );

    j.step("the Help menu's Copy Diagnostics does the same");
    let before = count(&shell.dump(), "copy");
    let sent = shell.action("hyprlayer::CopyDiagnostics");
    let (copied, d) = shell.wait(SETTLE, |d| {
        count(d, "copy") == before + 1 && titled(d, COPIED)
    });
    j.guard(
        "one more copy and the same toast",
        sent && copied,
        json!({ "registered": sent, "toast": face(&d) }),
    );

    j.step("a failed copy shows the bad toast");
    shell.cx.update(|cx| effects::fail(Op::Copy, true, cx));
    shell.click("settings:about:copy-diagnostics");
    let (failed, d) = shell.wait(SETTLE, |d| titled(d, "Couldn't copy diagnostics"));
    shell.cx.update(|cx| effects::fail(Op::Copy, false, cx));
    j.guard(
        "it names the failure",
        failed
            && toast(&d)["bad"] == json!(true)
            && toast(&d)["body"] == json!("the recorder failed this copy"),
        face(&d),
    );

    j.step("Reveal logs reveals the log directory, from the row and the Help menu");
    let logs = sandbox.root.join("denied").join("logs");
    let before = count(&shell.dump(), "reveal");
    shell.click("settings:about:reveal-logs");
    let (row, d) = shell.wait(PAINT, |d| count(d, "reveal") == before + 1);
    let revealed = last(&d)["path"] == json!(logs.display().to_string());
    let sent = shell.action("hyprlayer::RevealLogs");
    let (menu, d) = shell.wait(PAINT, |d| count(d, "reveal") == before + 2);
    j.guard(
        "each records a reveal of the client's log dir, which holds no log file in a test",
        row && revealed && sent && menu && last(&d)["path"] == json!(logs.display().to_string()),
        json!({ "row": row, "menu": menu, "logDir": revealed }),
    );

    j.step("a failed reveal shows the bad toast");
    shell.cx.update(|cx| effects::fail(Op::Reveal, true, cx));
    shell.click("settings:about:reveal-logs");
    let (failed, d) = shell.wait(PAINT, |d| titled(d, "Couldn't reveal the logs"));
    shell.cx.update(|cx| effects::fail(Op::Reveal, false, cx));
    j.guard(
        "it names the failure",
        failed
            && toast(&d)["bad"] == json!(true)
            && toast(&d)["body"] == json!("the recorder failed this reveal"),
        face(&d),
    );

    j.step("Send test posts the test notification");
    let shown = section(&mut shell, "notifications");
    let (notifies, sounds) = {
        let d = shell.dump();
        (count(&d, "notify"), count(&d, "sound"))
    };
    shell.click("settings:notifications:test");
    let (posted, d) = shell.wait(PAINT, |d| {
        count(d, "notify") == notifies + 1
            && d["shell"]["settings"]["page"]["test"] == json!("sent")
    });
    let notified = effects_of(&d)
        .into_iter()
        .rev()
        .find(|e| e["op"] == json!("notify"));
    let (sounded, d) = shell.wait(PAINT, |d| count(d, "sound") == sounds + usize::from(mac()));
    j.guard(
        "the recorder holds the test notification copy, the row says it was sent, and macOS plays the sound",
        shown
            && posted
            && sounded
            && notified == Some(json!({ "op": "notify", "title": TEST_TITLE, "body": TEST_BODY }))
            && painted(&d, "settings:notifications:test-status"),
        json!({ "notify": notified, "status": d["shell"]["settings"]["page"]["test"], "soundMatchesPlatform": sounded }),
    );

    j.step("a failed post says so");
    shell.cx.update(|cx| effects::fail(Op::Notify, true, cx));
    shell.click("settings:notifications:test");
    let (failed, d) = shell.wait(PAINT, |d| {
        d["shell"]["settings"]["page"]["test"] == json!("failed")
    });
    shell.cx.update(|cx| effects::fail(Op::Notify, false, cx));
    j.guard(
        "the row reads failed",
        failed && painted(&d, "settings:notifications:test-status"),
        json!({ "status": d["shell"]["settings"]["page"]["test"] }),
    );

    j.step("an action toast's button waits on its action, as `busyLabel` does");
    let runs = Rc::new(Cell::new(0));
    let settled = Rc::new(Cell::new(false));
    shell.nav(|n, _, cx| {
        let (runs, settled) = (runs.clone(), settled.clone());
        let toast = Toast::new(UPDATE, Tone::Ok)
            .awaited_action(RESTART, move |_, cx| {
                runs.set(runs.get() + 1);
                let settled = settled.clone();
                cx.spawn(async move |cx| {
                    while !settled.get() {
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                    }
                    After::Keep
                })
            })
            .busy_label(UPDATING);
        n.show_toast(toast, cx)
    });
    let (offered, _) = shell.wait(PAINT, |d| {
        titled(d, UPDATE) && toast(d)["action"] == json!(RESTART) && toast(d)["left"].is_null()
    });
    shell.click("toast:action");
    let (busy, d) = shell.wait(PAINT, |d| {
        toast(d)["action"] == json!(UPDATING) && toast(d)["busy"] == json!(true)
    });
    let busy_face = face(&d);
    shell.click("toast:action");
    shell.wait(Duration::from_millis(500), |_| false);
    let once = runs.get() == 1;
    settled.set(true);
    let (back, d) = shell.wait(PAINT, |d| {
        toast(d)["action"] == json!(RESTART) && toast(d)["busy"].is_null()
    });
    j.guard(
        "it reads Updating… and takes no second click until the action settles, then reads as before",
        offered && busy && once && back && runs.get() == 1,
        json!({ "busy": busy_face, "runs": runs.get(), "after": face(&d) }),
    );
    shell.click("toast:dismiss");
    shell.wait(PAINT, |d| toast(d).is_null());

    j.step("a timed action toast counts down like a plain one");
    shell.nav(|n, _, cx| {
        let toast = Toast::new(SENT, Tone::Ok)
            .action("Back to chat", |_, _| {})
            .timed();
        n.show_toast(toast, cx)
    });
    let (timed, d) = shell.wait(PAINT, |d| titled(d, SENT) && toast(d)["left"] == json!(5));
    let shown = face(&d);
    let (counted, _) = shell.wait(PAINT, |d| toast(d)["left"] == json!(3));
    let (hidden, _) = shell.wait(PAINT, |d| toast(d).is_null() && !painted(d, "toast"));
    j.guard(
        "it keeps its action, counts down from 5 and hides itself",
        timed && counted && hidden && shown["action"] == json!("Back to chat"),
        json!({ "toast": shown, "counted": counted, "hidden": hidden }),
    );

    j.step("granted access clears the dismissed flag");
    shell.quit();
    let mut stored = io.handle().block_on(settings(&mut j, &client));
    stored.full_disk_access_notice_dismissed = true;
    let primed = io
        .handle()
        .block_on(j.call(&client, Request::SetAppSettings { settings: stored }))
        .is_ok_and(|s| s["fullDiskAccessNoticeDismissed"] == json!(true));
    let mut granted = Shell::open_as(&io, &sandbox, "granted", |c| Config {
        disk_access: DiskAccess::Fixed(FullDiskAccess::Granted),
        ..c
    });
    let (connected, _) = granted.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    let cleared = dismissed_reads(&io, &mut j, &client, &mut granted, false);
    let d = granted.dump();
    j.guard(
        "from dismissed, an independent client reads the flag cleared, and no notice shows",
        primed && connected && cleared && toast(&d).is_null(),
        json!({ "primed": primed, "cleared": cleared, "toast": toast(&d) }),
    );

    j.step("a dropped link's notice replaces the toast, as `showLost` does");
    granted.nav(|n, _, cx| {
        let toast = Toast::new(UPDATE, Tone::Ok).action(RESTART, |_, _| {});
        n.show_toast(toast, cx)
    });
    let (up, _) = granted.wait(PAINT, |d| titled(d, UPDATE));
    granted.link().cut(true);
    let (replaced, d) = granted.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("lost") && painted(d, "recovery") && toast(d).is_null()
    });
    let during = json!({ "state": d["connection"]["state"], "recovery": painted(&d, "recovery"), "toast": toast(&d) });
    granted.link().cut(false);
    let (back, d) = granted.wait(Duration::from_secs(60), |d| {
        d["connection"]["state"] == json!("connected") && !painted(d, "recovery")
    });
    j.guard(
        "the sticky toast is gone while the link is down and doesn't come back with it",
        up && replaced && back && toast(&d).is_null() && !painted(&d, "toast"),
        json!({ "up": up, "during": during, "back": back, "after": toast(&d) }),
    );

    granted.quit();
    drop(server);
    j.finish();
}

#[test]
fn quit_prompt_stays_above_dialogs() {
    use gpui::{AppContext as _, ParentElement as _};
    use gpui_component::WindowExt as _;

    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_quit_above_dialogs", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(hyprlayer_e2e::flows::onboard(&mut j, &client));
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1280., 800.);
    j.step("connect and open/close 45 dialogs so gpui-component's next_dialog_id climbs past 35");
    let (connected, _) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, "projects-add")
    });
    j.guard(
        "the shell connects with the add button painted",
        connected,
        json!({}),
    );
    for _ in 0..45 {
        shell
            .cx
            .update_window(shell.window.into(), |_, window, cx| {
                hyprlayer_ui::dialog::open(window, cx, |dialog, _, _| dialog.child("spacer"));
                window.close_dialog(cx);
            })
            .expect("cycle a dialog");
        shell.cx.run_until_parked();
    }

    j.step("open Add project, type a partial URL, and trigger Quit");
    shell.click("projects-add");
    let (opened, _) = shell.wait(SETTLE, |d| painted(d, "add-url"));
    shell.click("add-url");
    shell.type_text("https://example.com/half-typed");
    let (typed, d) = shell.wait(PAINT, |d| {
        d["shell"]["addProject"]["url"] == json!("https://example.com/half-typed")
    });
    j.guard(
        "the 46th dialog is open with half-typed text",
        opened && typed,
        json!({ "url": d["shell"]["addProject"]["url"] }),
    );

    shell.action("hyprlayer::Quit");
    let (asked, _) = shell.wait(PAINT, |d| {
        d["shell"]["system"]["quit"]["open"] == json!(true) && painted(d, "quit:cancel")
    });
    let click_reply = shell.ask(json!({ "op": "click", "id": "quit:cancel" }));
    let (cancelled, d) = shell.wait(PAINT, |d| {
        d["shell"]["system"]["quit"]["open"] == json!(false) && !painted(d, "quit-dialog")
    });
    j.guard(
        "the quit prompt sits above the 46th dialog, takes clicks on Cancel, and preserves the dialog and its text",
        asked
            && click_reply["ok"] == json!(true)
            && cancelled
            && painted(&d, "add-url")
            && d["shell"]["addProject"]["url"] == json!("https://example.com/half-typed"),
        json!({
            "asked": asked,
            "clickOk": click_reply["ok"],
            "coveredBy": click_reply["coveredBy"],
            "cancelled": cancelled,
            "url": d["shell"]["addProject"]["url"],
        }),
    );

    j.step("Escape cancels a second quit prompt and restores keyboard focus to the open dialog");
    shell.action("hyprlayer::Quit");
    let (reopened, _) = shell.wait(PAINT, |d| {
        d["shell"]["system"]["quit"]["open"] == json!(true) && painted(d, "quit:confirm")
    });
    shell.key("escape");
    let (escaped, _) = shell.wait(PAINT, |d| {
        d["shell"]["system"]["quit"]["open"] == json!(false) && !painted(d, "quit-dialog")
    });
    shell.type_text("-more");
    let (kept_focus, d) = shell.wait(PAINT, |d| {
        d["shell"]["addProject"]["url"] == json!("https://example.com/half-typed-more")
    });
    j.guard(
        "Escape closes only the quit prompt and typing continues into the open dialog",
        reopened && escaped && kept_focus,
        json!({
            "reopened": reopened,
            "escaped": escaped,
            "url": d["shell"]["addProject"]["url"],
        }),
    );

    j.step("Enter confirms a third quit prompt");
    let quits_before = count(&shell.dump(), "quit");
    shell.action("hyprlayer::Quit");
    let (third, _) = shell.wait(PAINT, |d| {
        d["shell"]["system"]["quit"]["open"] == json!(true) && painted(d, "quit:confirm")
    });
    shell.key("enter");
    let (confirmed, d) = shell.wait(PAINT, |d| count(d, "quit") == quits_before + 1);
    j.guard(
        "Enter on the quit prompt triggers Quit",
        third && confirmed,
        json!({ "third": third, "quits": count(&d, "quit") - quits_before }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
