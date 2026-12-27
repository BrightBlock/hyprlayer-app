use std::time::Duration;

use hyprlayer_e2e::{Journey, Request, RuntimeEvent, Sandbox, Server, events_until, json, text};
use hyprlayer_server::client::RpcClient;

/// A few of the server's checks for a missing tool, then a full reprobe.
const FOUND: Duration = Duration::from_secs(30);
/// More than one check interval, so a spurious event would show up.
const QUIET: Duration = Duration::from_secs(5);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_installed_while_away() {
    let mut sandbox = Sandbox::new();
    // A login shell that adds to PATH sends its own BinariesChanged at startup, whenever it finishes,
    // and a shell the server doesn't know runs as /bin/sh, whose /etc/profile adds to it. This one
    // speaks sh and fails, so it adds nothing.
    let shell = sandbox.root.join("login-shell").join("sh");
    std::fs::create_dir_all(shell.parent().expect("the login shell's dir")).expect("create it");
    hyprlayer_core::process::write_executable(&shell, "#!/bin/sh\nexit 1\n").expect("write it");
    sandbox.set_env("SHELL", shell);
    let mut j = Journey::new("tool_installed_while_away", &sandbox);

    j.step("start without claude");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let mut events = client.take_events().expect("the client's runtime events");
    let claude = state(&mut j, &client, "claude").await;
    j.guard(
        "claude is missing",
        claude == "missing",
        json!({ "claude": claude }),
    );

    j.step("install claude without the window ever losing focus");
    let ran = sandbox.root.join("claude-ran");
    let claude = format!("#!/bin/sh\nprintf x >> '{}'\n", ran.display());
    sandbox.install_absent("claude", &claude);
    let heard = events_until(&mut events, FOUND, is_binaries_changed).await;
    j.guard(
        "the client hears the binaries changed",
        heard.iter().any(is_binaries_changed),
        json!({ "heard": heard.iter().any(is_binaries_changed) }),
    );
    let claude = state(&mut j, &client, "claude").await;
    j.guard(
        "claude is found without a redetect",
        claude == "ok",
        json!({ "claude": claude }),
    );

    j.step("install Antigravity, which the app can do without");
    sandbox.install_absent("antigravity", "#!/bin/sh\necho 1.7.0\n");
    let heard = events_until(&mut events, FOUND, is_binaries_changed).await;
    let agy = state(&mut j, &client, "agy").await;
    j.guard(
        "the client hears of it, and it is found",
        heard.iter().any(is_binaries_changed) && agy == "ok",
        json!({ "heard": heard.iter().any(is_binaries_changed), "agy": agy }),
    );

    j.step("with opencode still missing, the server stays quiet");
    let opencode = state(&mut j, &client, "opencode").await;
    let runs = || sandbox.read(&ran).unwrap_or_default().len();
    let before = runs();
    let heard = events_until(&mut events, QUIET, is_binaries_changed).await;
    j.guard(
        "its checks send no event and run nothing, not even a tool that never told its version",
        opencode == "missing" && !heard.iter().any(is_binaries_changed) && runs() == before,
        json!({
            "opencode": opencode,
            "heard": heard.iter().any(is_binaries_changed),
            "ran_again": runs() != before,
        }),
    );

    j.step("a focus change changes nothing");
    foreground(&mut j, &client, false).await;
    foreground(&mut j, &client, true).await;
    let heard = events_until(&mut events, QUIET, is_binaries_changed).await;
    j.guard(
        "no binaries event",
        !heard.iter().any(is_binaries_changed),
        json!({ "heard": heard.iter().any(is_binaries_changed) }),
    );

    j.finish();
}

async fn foreground(j: &mut Journey, client: &RpcClient, foreground: bool) {
    j.call(client, Request::SetForeground { foreground })
        .await
        .expect("set_foreground");
}

async fn state(j: &mut Journey, client: &RpcClient, name: &str) -> String {
    let bootstrap = j
        .call(client, Request::GetBootstrap {})
        .await
        .expect("get_bootstrap");
    bootstrap["binaries"]
        .as_array()
        .and_then(|all| all.iter().find(|s| text(s, "/name") == name))
        .map(|s| text(s, "/state/state"))
        .unwrap_or_default()
}

fn is_binaries_changed(event: &RuntimeEvent) -> bool {
    matches!(event, RuntimeEvent::BinariesChanged)
}
