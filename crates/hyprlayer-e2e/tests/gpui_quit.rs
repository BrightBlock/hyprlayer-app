//! Quitting (`ConfirmQuitDialog`, `request_quit`, `quit_app`) in the GPUI desktop on the effects
//! recorder: with confirm-quit on, the quit chord and the window's close button ask first; Cancel
//! and Escape keep the app; Quit, or Enter on it, records one quit; "Don't ask again" saves the
//! setting before quitting, and a failed save shows its error and stays; with confirm-quit off
//! both quit at once. Needs `--features gpui`.

use std::path::Path;
use std::time::Duration;

use hyprlayer_core::settings::AppSettings;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{mac, painted, Shell};
use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server, Value};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);

const DIALOG: &str = "quit-dialog";
const BODY: &str = "Agents, terminals, and scripts keep running on the server. Notifications pause until you reopen Hyprlayer.";

fn quit(d: &Value) -> &Value {
    &d["shell"]["system"]["quit"]
}

fn open(d: &Value) -> bool {
    quit(d)["open"] == json!(true) && painted(d, DIALOG)
}

fn closed(d: &Value) -> bool {
    quit(d)["open"] == json!(false) && !painted(d, DIALOG)
}

fn quits(d: &Value) -> usize {
    d["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["op"] == json!("quit"))
        .count()
}

fn chord() -> &'static str {
    if mac() {
        "cmd-q"
    } else {
        "ctrl-q"
    }
}

fn shown(d: &Value) -> Value {
    json!({
        "open": quit(d)["open"],
        "painted": painted(d, DIALOG),
        "dontAskAgain": quit(d)["dontAskAgain"],
        "busy": quit(d)["busy"],
        "error": quit(d)["error"].is_string(),
        "quits": quits(d),
    })
}

async fn confirm_quit(j: &mut Journey, client: &RpcClient) -> bool {
    let raw = j
        .call(client, Request::GetAppSettings {})
        .await
        .expect("get_app_settings");
    serde_json::from_value::<AppSettings>(raw)
        .expect("decode the settings")
        .quit
        .confirm
}

/// A directory where the server writes its temp file fails every settings write.
fn block_settings_writes(config: &Path, blocked: bool) {
    let tmp = config.join("settings.json.tmp");
    if blocked {
        std::fs::create_dir_all(&tmp).expect("block the settings write");
    } else {
        std::fs::remove_dir(&tmp).expect("unblock the settings write");
    }
}

fn ask(shell: &mut Shell) -> (bool, bool, Value) {
    let pressed = shell.key(chord());
    let (asked, d) = shell.wait(SETTLE, open);
    (pressed, asked, d)
}

#[test]
fn gpui_quit() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_quit", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let mut shell = Shell::open(&io, &sandbox);
    let (connected, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));

    j.step("with confirm-quit on, the quit chord asks first");
    let on = io.handle().block_on(confirm_quit(&mut j, &client));
    let (pressed, asked, d) = ask(&mut shell);
    j.guard(
        "the dialog opens with its copy, unticked, and nothing quits",
        connected
            && on
            && pressed
            && asked
            && quits(&d) == 0
            && quit(&d)["title"] == json!("Quit Hyprlayer?")
            && quit(&d)["body"] == json!(BODY)
            && quit(&d)["dontAskAgain"] == json!(false)
            && painted(&d, "quit:dont-ask")
            && painted(&d, "quit:cancel")
            && painted(&d, "quit:confirm"),
        json!({ "confirmQuit": on, "handled": pressed, "dialog": shown(&d), "title": quit(&d)["title"], "body": quit(&d)["body"] }),
    );

    j.step("Cancel and Escape keep the app");
    shell.click("quit:cancel");
    let (cancelled, _) = shell.wait(PAINT, closed);
    ask(&mut shell);
    let escaped = shell.key("escape");
    let (gone, d) = shell.wait(PAINT, closed);
    j.guard(
        "each closes the dialog and records no quit",
        cancelled && escaped && gone && quits(&d) == 0,
        json!({ "cancel": cancelled, "escape": gone, "dialog": shown(&d) }),
    );
    let (_, handled) = shell.chord("nav.settings");
    let (opened, _) = shell.wait(PAINT, |d| {
        d["shell"]["quickSettings"]["open"] == json!(true)
    });
    j.guard(
        "the shell's chords work again once the dialog is gone",
        handled && opened,
        json!({ "handled": handled, "quickSettings": opened }),
    );
    shell.key("escape");
    shell.wait(PAINT, |d| {
        d["shell"]["quickSettings"]["open"] == json!(false)
    });

    j.step("Quit records one quit and closes the dialog");
    ask(&mut shell);
    shell.click("quit:confirm");
    let (quitted, d) = shell.wait(SETTLE, |d| quits(d) == 1 && closed(d));
    let still = io.handle().block_on(confirm_quit(&mut j, &client));
    j.guard(
        "one quit, and confirm-quit stays on",
        quitted && still,
        json!({ "dialog": shown(&d), "confirmQuit": still }),
    );

    j.step("Enter presses Quit, which holds focus when the dialog opens");
    ask(&mut shell);
    let entered = shell.key("enter");
    let (quitted, d) = shell.wait(SETTLE, |d| quits(d) == 2 && closed(d));
    j.guard(
        "Enter records the second quit",
        entered && quitted,
        json!({ "handled": entered, "dialog": shown(&d) }),
    );

    j.step("a second quit request starts the dialog over");
    ask(&mut shell);
    shell.click("quit:dont-ask");
    let (ticked, _) = shell.wait(PAINT, |d| quit(d)["dontAskAgain"] == json!(true));
    let (pressed, again, d) = ask(&mut shell);
    let (reset, d) = if again {
        shell.wait(PAINT, |d| quit(d)["dontAskAgain"] == json!(false))
    } else {
        (false, d)
    };
    j.guard(
        "the box is ticked, then unticked by the next request, and nothing quits",
        ticked && pressed && again && reset && open(&d) && quits(&d) == 2,
        json!({ "ticked": ticked, "reset": reset, "dialog": shown(&d) }),
    );
    shell.key("escape");
    shell.wait(PAINT, closed);

    j.step("a failed save shows its error and does not quit");
    block_settings_writes(&sandbox.app_config, true);
    ask(&mut shell);
    shell.click("quit:dont-ask");
    shell.wait(PAINT, |d| quit(d)["dontAskAgain"] == json!(true));
    shell.click("quit:confirm");
    let (failed, d) = shell.wait(SETTLE, |d| {
        quit(d)["error"].is_string() && painted(d, "quit:error") && quit(d)["busy"] == json!(false)
    });
    let kept = io.handle().block_on(confirm_quit(&mut j, &client));
    j.guard(
        "the error shows in the open dialog, no quit is recorded and confirm-quit stays on",
        failed && open(&d) && quits(&d) == 2 && kept,
        json!({ "dialog": shown(&d), "confirmQuit": kept }),
    );
    shell.click("quit:error:dismiss");
    let (dismissed, d) = shell.wait(PAINT, |d| {
        quit(d)["error"].is_null() && !painted(d, "quit:error")
    });
    j.guard(
        "Dismiss clears the error and leaves the dialog open, still ticked",
        dismissed && open(&d) && quit(&d)["dontAskAgain"] == json!(true),
        shown(&d),
    );
    block_settings_writes(&sandbox.app_config, false);

    j.step("Don't ask again saves confirm-quit off, then quits");
    shell.click("quit:confirm");
    let (quitted, d) = shell.wait(SETTLE, |d| quits(d) == 3 && closed(d));
    let off = !io.handle().block_on(confirm_quit(&mut j, &client));
    j.guard(
        "the third quit lands after an independent client reads confirm-quit off",
        quitted && off,
        json!({ "dialog": shown(&d), "confirmQuitOff": off }),
    );

    j.step("with confirm-quit off, the chord and the close button quit at once");
    let pressed = shell.key(chord());
    let (chorded, _) = shell.wait(SETTLE, |d| quits(d) == 4);
    let kept_open = !shell.close_window();
    let (closed_now, d) = shell.wait(SETTLE, |d| quits(d) == 5);
    j.guard(
        "each records a quit with no dialog, and the window stays for the recorder",
        pressed && chorded && kept_open && closed_now && closed(&d),
        json!({ "handled": pressed, "windowStayed": kept_open, "dialog": shown(&d) }),
    );

    j.step("with confirm-quit on, the close button asks first");
    io.handle()
        .block_on(j.call(&client, Request::SetQuitConfirm { confirm: true }))
        .expect("set_quit_confirm");
    let kept_open = !shell.close_window();
    let (asked, d) = shell.wait(SETTLE, open);
    j.guard(
        "the dialog opens and nothing quits",
        kept_open && asked && quits(&d) == 5,
        json!({ "windowStayed": kept_open, "dialog": shown(&d) }),
    );
    shell.click("quit:confirm");
    let (quitted, d) = shell.wait(SETTLE, |d| quits(d) == 6 && closed(d));
    j.guard("its Quit records the quit", quitted, shown(&d));

    j.step("Tab cycles from the autofocused Quit, as useFocusTrap does over Tauri's tabbables");
    let ticked = |d: &Value| quit(d)["dontAskAgain"] == json!(true);
    let (_, reopened, _) = ask(&mut shell);
    let tab_to_box = shell.key("tab") && shell.key("space") && shell.wait(PAINT, ticked).0;
    let around_to_box = ["tab", "tab", "tab", "space"].iter().all(|k| shell.key(k))
        && shell.wait(PAINT, |d| !ticked(d)).0;
    shell.key("escape");
    shell.wait(PAINT, closed);
    let (_, back_asked, _) = ask(&mut shell);
    let shift_tab_to_cancel =
        shell.key("shift-tab") && shell.key("enter") && shell.wait(PAINT, closed).0;
    let cancelled = quits(&shell.dump()) == 6;
    j.guard(
        "Tab wraps from Quit to the box, then Cancel, Quit and the box; Shift-Tab steps back to Cancel",
        reopened && tab_to_box && around_to_box && back_asked && shift_tab_to_cancel && cancelled,
        json!({
            "tabToBox": tab_to_box,
            "aroundToBox": around_to_box,
            "shiftTabToCancel": shift_tab_to_cancel,
            "quits": quits(&shell.dump()),
        }),
    );

    block_settings_writes(&sandbox.app_config, true);
    let (_, asked, _) = ask(&mut shell);
    let box_back_to_quit = ["tab", "space", "shift-tab", "enter"]
        .iter()
        .all(|k| shell.key(k))
        && shell
            .wait(SETTLE, |d| {
                quit(d)["error"].is_string()
                    && painted(d, "quit:error")
                    && quit(d)["busy"] == json!(false)
            })
            .0;
    let tab_to_dismiss = ["tab", "tab", "enter"].iter().all(|k| shell.key(k))
        && shell
            .wait(PAINT, |d| quit(d)["error"].is_null() && open(d))
            .0;
    block_settings_writes(&sandbox.app_config, false);
    // The Dismiss that had focus unmounts in Tauri, leaving nothing focused for Enter to press.
    shell.key("enter");
    shell.wait(Duration::from_millis(500), |_| false);
    let enter_inert = open(&shell.dump());
    // `useFocusTrap` sends Tab from no tabbable (`at === -1`) to the first one, the box.
    let tab_to_first =
        shell.key("tab") && shell.key("space") && shell.wait(PAINT, |d| open(d) && !ticked(d)).0;
    shell.key("escape");
    let (gone, d) = shell.wait(PAINT, closed);
    j.guard(
        "Shift-Tab wraps from the box to Quit, and the error's Dismiss sits between the box and Cancel",
        asked && box_back_to_quit && tab_to_dismiss && gone && quits(&d) == 6,
        json!({ "boxBackToQuit": box_back_to_quit, "tabToDismiss": tab_to_dismiss, "quits": quits(&d) }),
    );
    j.guard(
        "after Dismiss nothing holds focus, so Enter quits nothing",
        enter_inert && quits(&d) == 6,
        json!({ "stillOpen": enter_inert, "quits": quits(&d) }),
    );
    j.guard(
        "then Tab re-enters at the first control, the box",
        tab_to_first,
        json!({ "tabToBox": tab_to_first }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
