//! The account button and popover (`AccountButton`, `AccountPopover`) in the GPUI title bar,
//! against stub Cognito. The effects recorder catches the browser's URL and the test walks it as
//! the browser: sign in waits and cancels, a decline shows its note, the exchange signs in while
//! the popover is closed, a failed and a clean sign-out, another client's changes reach the
//! button, and a dropped server keeps it shut. Needs `--features gpui`.

#[cfg(unix)]
use std::fs::Permissions;
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::time::Duration;

use hyprlayer_core::account::loopback::Loopback;
use hyprlayer_desktop::config::Config;
use hyprlayer_desktop::effects::{self, Op};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::cloud::{CLIENT_ID, SUCCESS_PAGE, Stub, location, query, spawn_browse};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, eventually, json};
use hyprlayer_server::client::RpcClient;
use tokio::sync::Notify;

const SETTLE: Duration = Duration::from_secs(30);
const PAINT: Duration = Duration::from_secs(10);
const IO: Duration = Duration::from_secs(10);

const BUTTON: &str = "account";
const PANEL: &str = "account:panel";

fn acct(d: &Value) -> &Value {
    &d["shell"]["account"]
}

fn open(d: &Value) -> bool {
    acct(d)["open"] == json!(true) && painted(d, PANEL)
}

fn closed(d: &Value) -> bool {
    acct(d)["open"] == json!(false) && !painted(d, PANEL)
}

fn route(d: &Value) -> &str {
    d["shell"]["route"]["page"].as_str().unwrap_or_default()
}

fn op<'a>(d: &'a Value, which: &str) -> &'a Value {
    &acct(d)[which]["state"]
}

fn signed_in(d: &Value) -> bool {
    acct(d)["status"] == json!("signedIn")
}

fn signed_out(d: &Value) -> bool {
    acct(d)["status"] == json!("signedOut")
}

/// The URLs the recorder caught, in order.
fn urls(d: &Value) -> Vec<String> {
    d["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["op"] == json!("openUrl"))
        .filter_map(|e| e["url"].as_str().map(str::to_string))
        .collect()
}

/// Anything recorded besides opening a URL.
fn others(d: &Value) -> usize {
    d["effects"].as_array().map_or(0, |a| {
        a.iter().filter(|e| e["op"] != json!("openUrl")).count()
    })
}

/// The desktop's loopback, from the logout URL's way back.
fn loopback_of(url: &str) -> String {
    query(url)
        .get("logout_uri")
        .and_then(|back| back.strip_suffix("/auth/loggedout"))
        .unwrap_or_default()
        .to_string()
}

fn port_of(base: &str) -> u16 {
    base.rsplit(':')
        .next()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0)
}

fn free(port: u16) -> bool {
    port != 0 && TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

fn face(d: &Value) -> Value {
    json!({
        "letters": acct(d)["letters"],
        "label": acct(d)["label"],
        "title": acct(d)["title"],
    })
}

/// The server can still read the account while its parent directory blocks deletion.
#[cfg(unix)]
fn block_delete(config: &Path) -> impl FnOnce() {
    use std::os::unix::fs::PermissionsExt;
    let before = std::fs::metadata(config)
        .expect("read configuration directory permissions")
        .permissions();
    std::fs::set_permissions(config, Permissions::from_mode(0o555)).expect("block the delete");
    move || std::fs::set_permissions(config, before).expect("unblock the delete")
}

#[cfg(windows)]
fn block_delete(config: &Path) -> impl FnOnce() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(config.join("account.json"))
        .expect("hold the account file open without delete sharing");
    move || drop(file)
}

async fn status(j: &mut Journey, client: &RpcClient) -> Value {
    j.call(client, Request::AccountStatus {})
        .await
        .unwrap_or_else(|e| json!({ "code": e.code }))
}

/// A sign-in through another client: its own loopback and browser, as `account_sign_in` does.
async fn sign_in_elsewhere(client: &RpcClient) -> bool {
    let Ok(loopback) = Loopback::bind_first(&[0]).await else {
        return false;
    };
    let base = format!("http://localhost:{}", loopback.port());
    let Ok(start) = client.account_start_sign_in(loopback.port()).await else {
        return false;
    };
    let walk = spawn_browse(&start.logout_url, &base);
    let cancel = Notify::new();
    let Ok(mut callback) = loopback
        .wait(IO, &start.state, &start.authorize_url, &cancel)
        .await
    else {
        return false;
    };
    let Some(code) = callback.code.clone() else {
        return false;
    };
    let finished = client.account_finish_sign_in(start.state, code).await;
    callback.reply(finished.is_ok()).await;
    let _ = walk.await;
    finished.is_ok()
}

fn open_popover(shell: &mut Shell) -> (bool, Value) {
    shell.click(BUTTON);
    shell.wait(PAINT, open)
}

fn sidebar(d: &Value) -> Option<bool> {
    d["shell"]["sidebarCollapsed"].as_bool()
}

/// Opens the popover, which takes focus, presses the chord, then closes it with Escape.
fn chord_while_open(shell: &mut Shell, id: &str, done: impl Fn(&Value) -> bool) -> bool {
    let (shown, _) = open_popover(shell);
    shell.chord(id);
    let (ran, _) = shell.wait(PAINT, done);
    shell.key("escape");
    let (gone, _) = shell.wait(PAINT, closed);
    shown && ran && gone
}

#[test]
fn gpui_account() {
    let io = Io::start();
    let stub = io.handle().block_on(Stub::start());
    let mut sandbox = Sandbox::new();
    sandbox.set_env("HYPRLAYER_CLOUD_LOGIN_URL", stub.base.clone());
    sandbox.set_env("HYPRLAYER_CLOUD_API_URL", stub.base.clone());
    sandbox.set_env("HYPRLAYER_CLOUD_CLIENT_ID", CLIENT_ID);
    let mut j = Journey::new("gpui_account", &sandbox);
    j.alias(stub.base.clone(), "$CLOUD");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    // The registered ports belong to every app on the machine; a test takes any free one.
    let mut shell = Shell::open_as(&io, &sandbox, "desktop", |c| Config {
        loopback_ports: vec![0],
        ..c
    });

    j.step("signed out, the button opens and closes the popover");
    let (ready, d) = shell.wait(SETTLE, |d| {
        d["connection"]["state"] == json!("connected") && painted(d, BUTTON) && signed_out(d)
    });
    j.guard(
        "signed out, it shows the Hyprlayer mark labelled Sign in",
        ready
            && acct(&d)["letters"].is_null()
            && acct(&d)["label"] == json!("Sign in")
            && acct(&d)["title"] == json!("Sign in with GitHub")
            && acct(&d)["expanded"] == json!(false),
        json!({ "status": acct(&d)["status"], "face": face(&d) }),
    );
    let (shown, d) = open_popover(&mut shell);
    j.guard(
        "a click opens it on Sign in with GitHub, the button marked open",
        shown
            && acct(&d)["expanded"] == json!(true)
            && painted(&d, "account:heading")
            && painted(&d, "account:sign-in")
            && !painted(&d, "account:waiting")
            && acct(&d)["error"].is_null(),
        json!({
            "expanded": acct(&d)["expanded"],
            "heading": painted(&d, "account:heading"),
            "signIn": painted(&d, "account:sign-in"),
            "error": acct(&d)["error"],
        }),
    );
    let escaped = shell.key("escape");
    let (gone, _) = shell.wait(PAINT, closed);
    open_popover(&mut shell);
    shell.click(BUTTON);
    let (toggled, _) = shell.wait(PAINT, closed);
    open_popover(&mut shell);
    // The status bar's server item sits under the backdrop, which takes the press.
    shell.click("status");
    let (outside, d) = shell.wait(PAINT, closed);
    j.guard(
        "Escape, the button and a press outside each close it",
        escaped && gone && toggled && outside && !painted(&d, "status-popover"),
        json!({ "escape": gone, "button": toggled, "outside": outside }),
    );

    j.step("app chords run while the popover holds focus");
    // The panel chord acts only on a project page, the one with a panel.
    shell.click(&format!("projects:{project}"));
    shell.wait(PAINT, |d| route(d) == "board");
    let before = sidebar(&shell.dump());
    let sidebar_ran = chord_while_open(&mut shell, "view.toggleProjectSidebar", |d| {
        sidebar(d) != before
    });
    let sidebar_back = chord_while_open(&mut shell, "view.toggleProjectSidebar", |d| {
        sidebar(d) == before
    });
    let library = chord_while_open(&mut shell, "nav.library", |d| route(d) == "library");
    let home = chord_while_open(&mut shell, "nav.dashboard", |d| route(d) == "home");
    j.guard(
        "the sidebar, Library and Dashboard chords each run with the popover open, and Escape still closes it",
        sidebar_ran && sidebar_back && library && home,
        json!({ "sidebar": sidebar_ran && sidebar_back, "library": library, "dashboard": home }),
    );

    j.step("Sign in opens the browser once and waits for GitHub");
    open_popover(&mut shell);
    shell.click("account:sign-in");
    let (waiting, d) = shell.wait(SETTLE, |d| {
        op(d, "signIn") == "pending"
            && urls(d).len() == 1
            && painted(d, "account:waiting")
            && painted(d, "account:cancel")
    });
    let url = urls(&d).first().cloned().unwrap_or_default();
    let loopback = loopback_of(&url);
    j.alias(loopback.clone(), "$LOOPBACK");
    let port = port_of(&loopback);
    let logout = query(&url);
    j.guard(
        "the recorder holds one URL, the stub's logout page returning to the desktop's loopback",
        waiting
            && location(&url) == format!("{}/logout", stub.base)
            && logout.get("client_id").map(String::as_str) == Some(CLIENT_ID)
            && loopback.starts_with("http://localhost:")
            && others(&d) == 0
            && !painted(&d, "account:sign-in"),
        json!({ "at": location(&url), "params": logout, "otherEffects": others(&d) }),
    );

    j.step("Cancel ends the attempt with no note");
    let held = !free(port);
    shell.click("account:cancel");
    let (idle, d) = shell.wait(SETTLE, |d| {
        op(d, "signIn") == "idle" && painted(d, "account:sign-in") && !painted(d, "account:waiting")
    });
    let released = io.handle().block_on(eventually(IO, || free(port)));
    let read = io.handle().block_on(status(&mut j, &client));
    j.guard(
        "it returns to Sign in with no error, the loopback is let go, and the server reads signed out",
        held && idle
            && acct(&d)["error"].is_null()
            && !painted(&d, "account:error")
            && released
            && read == json!({ "state": "signedOut" }),
        json!({ "heldWhileWaiting": held, "error": acct(&d)["error"], "released": released, "status": read }),
    );

    j.step("a declined sign-in shows its note until dismissed");
    stub.state().deny = true;
    shell.click("account:sign-in");
    let (started, d) = shell.wait(SETTLE, |d| {
        op(d, "signIn") == "pending" && urls(d).len() == 2
    });
    let url = urls(&d).get(1).cloned().unwrap_or_default();
    let loopback = loopback_of(&url);
    j.alias(loopback.clone(), "$LOOPBACK");
    let walk = {
        let _rt = io.handle().enter();
        spawn_browse(&url, &loopback)
    };
    let (failed, d) = shell.wait(SETTLE, |d| {
        op(d, "signIn") == "failed" && painted(d, "account:error") && painted(d, "account:sign-in")
    });
    let walk = io.handle().block_on(walk).expect("the browser walk");
    stub.state().deny = false;
    j.guard(
        "GitHub's refusal shows the note under Sign in, and the browser gets the local page",
        started
            && failed
            && acct(&d)["error"]["code"] == json!("account_sign_in_failed")
            && walk.page.contains("Sign-in was cancelled")
            && signed_out(&d),
        json!({ "error": acct(&d)["error"], "localPage": walk.page.contains("Sign-in was cancelled") }),
    );
    shell.click("account:error:dismiss");
    let (dismissed, d) = shell.wait(PAINT, |d| {
        op(d, "signIn") == "idle" && !painted(d, "account:error")
    });
    j.guard(
        "Dismiss clears it and the popover stays open",
        dismissed && open(&d) && acct(&d)["error"].is_null(),
        json!({ "error": acct(&d)["error"], "open": open(&d) }),
    );

    j.step("the sign-in outlives the popover and the stub's exchange signs in");
    shell.click("account:sign-in");
    let (started, d) = shell.wait(SETTLE, |d| {
        op(d, "signIn") == "pending" && urls(d).len() == 3
    });
    let url = urls(&d).get(2).cloned().unwrap_or_default();
    let loopback = loopback_of(&url);
    j.alias(loopback.clone(), "$LOOPBACK");
    shell.key("escape");
    let (shut, d) = shell.wait(PAINT, |d| closed(d) && op(d, "signIn") == "pending");
    let still_waiting = shut && op(&d, "signIn") == "pending";
    let walk = {
        let _rt = io.handle().enter();
        spawn_browse(&url, &loopback)
    };
    let (landed, d) = shell.wait(SETTLE, |d| signed_in(d) && op(d, "signIn") == "idle");
    let walk = io.handle().block_on(walk).expect("the browser walk");
    j.guard(
        "closed, it keeps waiting, and the browser's return turns the button into initials",
        started
            && still_waiting
            && landed
            && walk.hops.last().map(String::as_str) == Some(SUCCESS_PAGE)
            && acct(&d)["letters"] == json!("OC")
            && acct(&d)["label"] == json!("Account: Octo Cat")
            && acct(&d)["title"] == json!("Octo Cat")
            && closed(&d),
        json!({ "waitedClosed": still_waiting, "hops": walk.hops, "face": face(&d) }),
    );
    let read = io.handle().block_on(status(&mut j, &client));
    let (shown, d) = open_popover(&mut shell);
    j.guard(
        "an independent client reads Octo Cat, and the popover shows the name, email and Sign out",
        read == json!({ "state": "signedIn", "name": "Octo Cat", "email": "octo@hyprlayer.invalid" })
            && shown
            && acct(&d)["name"] == json!("Octo Cat")
            && acct(&d)["email"] == json!("octo@hyprlayer.invalid")
            && painted(&d, "account:who")
            && painted(&d, "account:sign-out")
            && !painted(&d, "account:sign-in"),
        json!({
            "status": read,
            "name": acct(&d)["name"],
            "email": acct(&d)["email"],
            "signOut": painted(&d, "account:sign-out"),
        }),
    );

    j.step("a failed sign-out shows its note until dismissed");
    let unblock_delete = block_delete(&sandbox.app_config);
    shell.click("account:sign-out");
    let (failed, d) = shell.wait(SETTLE, |d| {
        op(d, "signOut") == "failed" && painted(d, "account:sign-out-error")
    });
    unblock_delete();
    let read = io.handle().block_on(status(&mut j, &client));
    j.guard(
        "the note shows and the account stays signed in",
        failed && signed_in(&d) && read["state"] == json!("signedIn"),
        json!({ "error": acct(&d)["error"].get("code"), "status": read["state"] }),
    );
    shell.click("account:sign-out-error:dismiss");
    let (dismissed, d) = shell.wait(PAINT, |d| {
        op(d, "signOut") == "idle" && !painted(d, "account:sign-out-error")
    });
    j.guard(
        "Dismiss clears it and the popover stays open",
        dismissed && open(&d) && signed_in(&d),
        json!({ "open": open(&d), "status": acct(&d)["status"] }),
    );

    j.step("Sign out returns the button to the mark");
    let mark = stub.mark();
    shell.click("account:sign-out");
    let (out, d) = shell.wait(SETTLE, |d| {
        signed_out(d) && painted(d, "account:sign-in") && op(d, "signOut") == "idle"
    });
    let read = io.handle().block_on(status(&mut j, &client));
    let revoked = stub.since(mark, "POST", "/oauth2/revoke").len();
    j.guard(
        "it revokes the session, shows Sign in with GitHub, and an independent client reads signed out",
        out && acct(&d)["letters"].is_null()
            && acct(&d)["label"] == json!("Sign in")
            && read == json!({ "state": "signedOut" })
            && revoked == 1,
        json!({ "face": face(&d), "status": read, "revokes": revoked }),
    );
    shell.key("escape");
    shell.wait(PAINT, closed);

    j.step("another client's sign-in and sign-out reach the button");
    let fetches = acct(&shell.dump())["fetches"].as_u64().unwrap_or(0);
    let elsewhere = io.handle().block_on(sign_in_elsewhere(&client));
    let (followed, d) = shell.wait(SETTLE, |d| {
        acct(d)["letters"] == json!("OC") && acct(d)["fetches"].as_u64() > Some(fetches)
    });
    j.guard(
        "AccountChanged re-reads the status, and the initials appear without a click",
        elsewhere && followed && closed(&d),
        json!({ "signedInElsewhere": elsewhere, "face": face(&d), "reread": acct(&d)["fetches"].as_u64() > Some(fetches) }),
    );
    let signed_off = io
        .handle()
        .block_on(j.call(&client, Request::AccountSignOut {}))
        .is_ok();
    let (back, d) = shell.wait(SETTLE, |d| signed_out(d) && acct(d)["letters"].is_null());
    j.guard(
        "and its sign-out brings the mark back",
        signed_off && back,
        json!({ "face": face(&d) }),
    );

    j.step("a failed browser open during sign-in shows Couldn't open the browser");
    open_popover(&mut shell);
    shell.cx.update(|cx| effects::fail(Op::OpenUrl, true, cx));
    shell.click("account:sign-in");
    let (open_failed, d) = shell.wait(SETTLE, |d| {
        op(d, "signIn") == "failed" && painted(d, "account:error")
    });
    shell.cx.update(|cx| effects::fail(Op::OpenUrl, false, cx));
    let message = acct(&d)["error"]["message"].as_str().unwrap_or_default();
    j.guard(
        "sign-in surfaces Couldn't open the browser and does not stay waiting",
        open_failed && message.starts_with("Couldn't open the browser"),
        json!({ "message": message }),
    );
    shell.click("account:error:dismiss");
    shell.key("escape");
    let _ = shell.wait(PAINT, closed);

    j.step("a dropped server closes it and keeps it shut");
    open_popover(&mut shell);
    let killed = io.handle().block_on(server.kill());
    let (lost, d) = shell.wait(SETTLE, |d| d["connection"]["state"] != json!("connected"));
    let closed_on_drop = closed(&d);
    shell.click(BUTTON);
    let d = shell.dump();
    j.guard(
        "the popover closes on the drop, and a click doesn't open it",
        killed && lost && closed_on_drop && closed(&d) && acct(&d)["expanded"] == json!(false),
        json!({ "closedOnDrop": closed_on_drop, "afterClick": closed(&d) }),
    );

    shell.quit();
    j.finish();
}
