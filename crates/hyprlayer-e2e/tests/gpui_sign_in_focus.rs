//! A sign-in made outside the app reaches the GPUI client's open pages when its window comes back:
//! Discover, Add project's owners and recent repos, the GitHub login, the Claude, Codex and
//! OpenCode harness tabs. Needs `--features gpui`.
// windows: the stub CLIs are `#!/bin/sh` scripts.
#![cfg(unix)]

use std::time::Duration;

use hyprlayer_desktop::features::settings::{HarnessTab, Section};
use hyprlayer_desktop::io::Io;
use hyprlayer_desktop::navigation::Route;
use hyprlayer_e2e::desktop::{painted, Shell};
use hyprlayer_e2e::fake_gh::{self, set_repos, FakeRepo};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{json, Journey, Sandbox, Server, Value};

const SETTLE: Duration = Duration::from_secs(30);

/// Longer than a signed-out Claude, Codex or GitHub login answer stays good.
const SIGNED_OUT_STALE: Duration = Duration::from_secs(11);

const CLAUDE: &str = r#"#!/bin/sh
marker="$(dirname "$0")/../claude-signed-in"
case "$1" in
  --version) echo "2.1.322 (Claude Code)"; exit 0 ;;
  auth)
    if [ -e "$marker" ]; then echo '{"loggedIn":true}'; else echo '{"loggedIn":false}'; fi
    exit 0 ;;
esac
while IFS= read -r line; do
  case "$line" in
    *list_models*)
      if [ -e "$marker" ]; then models='[{"value":"e2e-model"}]'; else models='[]'; fi
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"hyprlayer-list-models","response":{"models":%s}}}\n' "$models" ;;
  esac
done
"#;

const CODEX: &str = r#"#!/bin/sh
marker="$(dirname "$0")/../codex-signed-in"
if [ "$1" = --version ]; then echo "codex-cli 0.164.0"; exit 0; fi
[ "$1" = app-server ] || exit 0
while IFS= read -r line; do
  case "$line" in
    *account/read*)
      if [ -e "$marker" ]; then account='{"type":"chatgpt"}'; else account=null; fi
      printf '{"id":2,"result":{"account":%s}}\n' "$account" ;;
    *model/list*) echo '{"id":3,"result":{"data":[]}}' ;;
    *'"initialize"'*) echo '{"id":1,"result":{}}' ;;
  esac
done
"#;

fn discover(d: &Value) -> &Value {
    &d["shell"]["dashboard"]["discover"]
}

fn rows(d: &Value) -> usize {
    discover(d)["body"]["repos"].as_array().map_or(0, Vec::len)
}

fn owners(d: &Value) -> &Value {
    &d["shell"]["addProject"]["owners"]
}

fn page(d: &Value) -> &Value {
    &d["shell"]["settings"]["page"]
}

fn tab<'a>(d: &'a Value, harness: &str) -> &'a Value {
    &page(d)[harness]
}

/// The user switches to another app, as to sign in there, and back.
fn come_back(shell: &mut Shell) {
    shell.set_active(false);
    shell.set_active(true);
}

fn linger(shell: &mut Shell) {
    shell.wait(SIGNED_OUT_STALE, |_| false);
}

fn harness_tab(shell: &mut Shell, tab: HarnessTab) {
    shell.nav(move |n, _, cx| n.open_settings(Section::Harnesses, Some(tab), cx));
}

#[test]
fn gpui_sign_in_focus() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    let mut j = Journey::new("gpui_sign_in_focus", &sandbox);
    let gh = fake_gh::stage(&sandbox, env!("CARGO_BIN_EXE_fake_gh"));
    set_repos(
        &gh,
        &[FakeRepo {
            full_name: "e2e/aurora",
            description: None,
            private: false,
            pushed_at: None,
        }],
    );
    sandbox.stage_tool("claude", CLAUDE);
    sandbox.stage_tool("codex", CODEX);
    let gh_down = gh.join("FAIL");
    let sign_out = || std::fs::write(&gh_down, "").expect("sign gh out");
    let sign_in = || std::fs::remove_file(&gh_down).expect("sign gh in");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();
    io.handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let mut shell = Shell::open(&io, &sandbox);
    shell.resize(1280.0, 1600.0);

    j.step("Discover, open and empty, lists the repositories on the way back");
    sign_out();
    shell.wait(SETTLE, |d| painted(d, "dashboard:discover"));
    shell.click("dashboard:discover");
    let (empty, _) = shell.wait(SETTLE, |d| {
        discover(d)["body"]["kind"] == json!("empty") && discover(d)["fetching"] == json!(false)
    });
    sign_in();
    come_back(&mut shell);
    let (listed, d) = shell.wait(SETTLE, |d| {
        rows(d) == 1 && discover(d)["fetching"] == json!(false)
    });
    j.guard(
        "signed in elsewhere: the rows appear with no click",
        empty && listed,
        json!({ "empty": empty, "body": discover(&d)["body"] }),
    );
    let fetches = discover(&d)["fetches"].clone();
    come_back(&mut shell);
    let d = shell.dump();
    j.guard(
        "a list just read is not read again",
        discover(&d)["fetches"] == fetches && discover(&d)["fetching"] == json!(false),
        json!({ "same": discover(&d)["fetches"] == fetches }),
    );
    shell.key("escape");
    shell.nav(|n, _, cx| n.go(Route::Home, cx));
    shell.wait(SETTLE, |d| discover(d).is_null() && !painted(d, "discover"));

    j.step("Add project's owners and recent repos are read again on the way back");
    sign_out();
    shell.chord("project.open");
    shell.wait(SETTLE, |d| painted(d, "add-mode-create"));
    shell.click("add-mode-create");
    let (unreachable, _) = shell.wait(SETTLE, |d| owners(d) == &json!("unreachable"));
    sign_in();
    come_back(&mut shell);
    let (ready, d) = shell.wait(SETTLE, |d| owners(d) == &json!("ready"));
    j.guard(
        "the owners arrive",
        unreachable && ready,
        json!({ "before": unreachable, "owners": owners(&d) }),
    );
    sign_out();
    shell.click("add-mode-clone");
    let row = "add-recent:e2e/aurora";
    let (none, _) = shell.wait(SETTLE, |d| {
        painted(d, "add-url") && !painted(d, "add-recents-loading:spinner") && !painted(d, row)
    });
    sign_in();
    come_back(&mut shell);
    let (recent, _) = shell.wait(SETTLE, |d| painted(d, row));
    j.guard(
        "the recent repos arrive",
        none && recent,
        json!({ "before": none, "listed": recent }),
    );
    shell.key("escape");
    shell.wait(SETTLE, |d| d["shell"]["addProject"].is_null());

    j.step("the GitHub login is read again on the way back");
    sign_out();
    shell.nav(|n, _, cx| n.open_settings(Section::Git, None, cx));
    let login = |d: &Value| page(d)["github"].clone();
    let (unknown, _) = shell.wait(SETTLE, |d| {
        login(d)["loaded"] == json!(true) && login(d)["username"].is_null()
    });
    linger(&mut shell);
    sign_in();
    come_back(&mut shell);
    let (known, d) = shell.wait(SETTLE, |d| login(d)["username"].is_string());
    j.guard(
        "the login appears",
        unknown && known,
        json!({ "before": unknown, "github": login(&d) }),
    );

    j.step("the Claude tab's account and models are read again on the way back");
    harness_tab(&mut shell, HarnessTab::Claude);
    let connected = |d: &Value| tab(d, "claude")["authStatus"]["value"]["connected"].clone();
    let models = |d: &Value| tab(d, "claude")["probe"]["value"].clone();
    let (out, _) = shell.wait(SETTLE, |d| {
        connected(d) == json!(false) && models(d) == json!(0)
    });
    linger(&mut shell);
    std::fs::write(sandbox.root.join("claude-signed-in"), "").expect("sign claude in");
    come_back(&mut shell);
    let (back, d) = shell.wait(SETTLE, |d| {
        connected(d) == json!(true) && models(d) == json!(1)
    });
    j.guard(
        "connected, with the account's model",
        out && back,
        json!({ "before": out, "connected": connected(&d), "models": models(&d) }),
    );

    j.step("the Codex tab's account is read again on the way back");
    harness_tab(&mut shell, HarnessTab::Codex);
    let method = |d: &Value| tab(d, "codex")["probe"]["value"]["auth"]["method"].clone();
    let (out, _) = shell.wait(SETTLE, |d| {
        tab(d, "codex")["probe"]["value"]["auth"].is_object() && method(d).is_null()
    });
    linger(&mut shell);
    std::fs::write(sandbox.root.join("codex-signed-in"), "").expect("sign codex in");
    come_back(&mut shell);
    let (back, d) = shell.wait(SETTLE, |d| method(d) == json!("chatgpt"));
    j.guard(
        "signed in",
        out && back,
        json!({ "before": out, "method": method(&d) }),
    );

    j.step("the OpenCode tab's keys are read again on the way back");
    harness_tab(&mut shell, HarnessTab::Opencode);
    let keys = |d: &Value| tab(d, "opencode")["auth"]["value"].clone();
    let (out, _) = shell.wait(SETTLE, |d| keys(d) == json!([]));
    let auth = sandbox.home.join(".local/share/opencode/auth.json");
    std::fs::create_dir_all(auth.parent().expect("auth dir")).expect("create the auth dir");
    std::fs::write(&auth, r#"{"openai":{"type":"api","key":"sk-e2e"}}"#).expect("add a key");
    come_back(&mut shell);
    let (back, d) = shell.wait(SETTLE, |d| keys(d).as_array().is_some_and(|k| k.len() == 1));
    j.guard(
        "the key is listed",
        out && back,
        json!({ "before": out, "listed": keys(&d).as_array().map(Vec::len) }),
    );

    shell.quit();
    drop(server);
    j.finish();
}
