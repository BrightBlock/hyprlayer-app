//! Closing an attached PTY agent's tab in the GPUI client: a running agent only detaches, and one a
//! server restart left stopped is closed for good, so its spawner's `message_agent` can't resume it
//! into the tab a person closed. A restart reopens an idle agent's open tab, so the engine has no
//! command across this one and the reopen fails. Against `agent_stub`'s PTY claude. Needs
//! `--features gpui`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use hyprlayer_core::models::PtyAgentState;
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::agent_stub::{
    PTY_CLAUDE, appears, install, launch_log, launch_pty, set_engine, update_settings,
};
use hyprlayer_e2e::desktop::{Shell, painted};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, Value, json, text};
use hyprlayer_server::client::RpcClient;

const SETTLE: Duration = Duration::from_secs(30);

fn tab_keys(dump: &Value) -> Vec<String> {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .filter_map(|t| t["key"].as_str().map(str::to_string))
        .collect()
}

fn tab_count(dump: &Value) -> usize {
    dump["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .count()
}

fn open(shell: &mut Shell, ws: &str) -> bool {
    let row = format!("workstreams:{ws}");
    shell.wait(SETTLE, |d| painted(d, &row)).0 && shell.click(&row)
}

/// Shows the tab keyed `key` and closes it; `tab.close` keeps a workstream's last tab, so another opens first.
/// The `+` is clicked: off macOS a focused terminal takes `tab.new`'s ctrl+t, as xterm does.
fn close_tab(shell: &mut Shell, key: &str) -> bool {
    let d = shell.dump();
    let count = tab_count(&d);
    let pane = d["shell"]["tabs"]["focused"].as_u64().unwrap_or(1);
    let added =
        shell.click(&format!("tab-new:{pane}")) && shell.wait(SETTLE, |d| tab_count(d) > count).0;
    let back = select(shell, key);
    let closing = shell.chord("tab.close").1;
    let gone = shell
        .wait(SETTLE, |d| !tab_keys(d).iter().any(|k| k == key))
        .0;
    added && back && closing && gone
}

#[test]
fn gpui_pty_close() {
    let io = Io::start();
    let sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let pty_claude = install(&sandbox, "pty-claude", PTY_CLAUDE);
    let mut j = Journey::new("gpui_pty_close", &sandbox);
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let (server, client) = io.handle().block_on(boot(&mut j, &sandbox));
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let view = io
        .handle()
        .block_on(create_workstream(&mut j, &client, &project, "Close"));
    let ws = text(&view, "/item/id");
    j.alias(&ws, "$WS");
    io.handle()
        .block_on(set_engine(&mut j, &client, "claude-code", &pty_claude, &[]));
    let live = io.handle().block_on(launch(&sandbox, &client, &ws));
    let stopped = io.handle().block_on(launch(&sandbox, &client, &ws));
    j.alias(&live, "$LIVE");
    j.alias(&stopped, "$STOPPED");
    let (live_key, stopped_key) = (format!("attach@{live}"), format!("attach@{stopped}"));

    j.step("the workstream attaches both running PTY agents");
    let mut shell = Shell::open(&io, &sandbox);
    let project_row = format!("projects:{project}");
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let shown = open(&mut shell, &ws);
    let (attached, d) = shell.wait(SETTLE, |d| {
        let keys = tab_keys(d);
        keys.contains(&live_key) && keys.contains(&stopped_key)
    });
    j.guard(
        "both agents have attached tabs",
        shown && attached,
        json!({ "tabs": tab_keys(&d).len() }),
    );

    j.step("closing a running agent's attached tab only detaches");
    let closed = close_tab(&mut shell, &live_key);
    // A detach sends nothing, so give a wrong close time to land before reading.
    std::thread::sleep(Duration::from_secs(2));
    let running = io.handle().block_on(listed(&client, &live));
    j.guard(
        "the tab goes and the agent still runs",
        closed && running,
        json!({ "closed": closed, "running": running }),
    );

    j.step("after a server restart that can't reopen it, the other agent's restored tab shows it stopped");
    // The tab state reaches disk on the io thread.
    std::thread::sleep(Duration::from_secs(1));
    let mut next = None;
    // An engine with no command can't relaunch, so the reopen fails and leaves the agent stopped.
    io.handle().block_on(update_settings(&mut j, &client, |s| {
        let claude = s
            .multiplexer
            .engines
            .iter_mut()
            .find(|e| e.id == "claude-code");
        claude.expect("the claude engine").command = String::new();
    }));
    let mut shell = shell.reopen_after(&io, &sandbox, |_| {
        let stop = io.handle().block_on(server.shutdown(&client));
        assert!(stop.status.success(), "the server stops cleanly");
        next = Some(io.handle().block_on(boot(&mut j, &sandbox)));
    });
    let (server, client) = next.expect("the server restarted");
    let listed_stopped = io.handle().block_on(stopped_list(&client, &stopped));
    shell.wait(SETTLE, |d| painted(d, &project_row));
    shell.click(&project_row);
    let shown = open(&mut shell, &ws);
    let (restored, d) = shell.wait(SETTLE, |d| tab_keys(d).contains(&stopped_key));
    j.guard(
        "it is listed as stopped, and its tab is back",
        listed_stopped && shown && restored,
        json!({ "stopped": listed_stopped, "tabs": tab_keys(&d) }),
    );

    j.step("the stopped agent's Restart bar sits under its terminal, over none of its rows");
    let picked = select(&mut shell, &stopped_key);
    let (ended, _) = shell.wait(SETTLE, |d| painted(d, "terminal-ended"));
    shell.next_frames(2);
    let grid = shell.bounds_of("terminal-grid");
    let bar = shell.bounds_of("terminal-ended");
    let clear = (grid.zip(bar)).is_some_and(|(grid, bar)| grid.bottom() <= bar.top());
    j.guard(
        "the terminal's last row ends above the bar",
        picked && ended && clear,
        json!({ "ended": ended, "clear": clear }),
    );

    j.step("closing the stopped agent's tab drops it, so nothing resumes it");
    let closed = close_tab(&mut shell, &stopped_key);
    let dropped = io
        .handle()
        .block_on(until(|| async { !stopped_list(&client, &stopped).await }));
    j.guard(
        "the tab goes and the agent is no longer listed as stopped",
        closed && dropped,
        json!({ "closed": closed, "dropped": dropped }),
    );

    shell.quit();
    let stop = io.handle().block_on(server.shutdown(&client));
    j.guard(
        "the server stops cleanly",
        stop.status.success(),
        json!({ "exit": stop.status.code() }),
    );
    j.finish();
}

/// Shows the tab keyed `key`, by its pill.
fn select(shell: &mut Shell, key: &str) -> bool {
    let id = shell.dump()["shell"]["tabs"]["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["tabs"].as_array().into_iter().flatten())
        .find(|t| t["key"].as_str() == Some(key))
        .and_then(|t| t["id"].as_u64());
    id.is_some_and(|id| shell.show_tab(id as u32))
}

async fn boot(j: &mut Journey, sandbox: &Sandbox) -> (Server, Arc<RpcClient>) {
    let server = Server::start(sandbox).await;
    let client = server.client();
    j.call(
        &client,
        Request::SetEnvOverlay {
            vars: BTreeMap::from([("HYPRLAYER_E2E".to_string(), "1".to_string())]),
        },
    )
    .await
    .expect("set_env_overlay");
    (server, client)
}

/// A desktop launch, idle with its hooks reporting, so a server stop leaves its row.
async fn launch(sandbox: &Sandbox, client: &RpcClient, ws: &str) -> String {
    let (launched, _events) = launch_pty(client, ws, "claude-code").await;
    let terminal = launched.terminal_id;
    appears(&launch_log(sandbox, &terminal).join("hooks.log")).await;
    let idle = until(|| async {
        client.list_pty_agents(None).await.is_ok_and(|list| {
            list.iter()
                .any(|a| a.terminal_id == terminal && a.state == PtyAgentState::Idle)
        })
    })
    .await;
    assert!(idle, "terminal {terminal} goes idle");
    terminal
}

async fn listed(client: &RpcClient, terminal: &str) -> bool {
    client
        .list_pty_agents(None)
        .await
        .is_ok_and(|list| list.iter().any(|a| a.terminal_id == terminal))
}

async fn stopped_list(client: &RpcClient, terminal: &str) -> bool {
    client
        .list_stopped_pty_agents()
        .await
        .is_ok_and(|list| list.iter().any(|a| a.terminal_id == terminal))
}

async fn until<F: std::future::Future<Output = bool>>(check: impl Fn() -> F) -> bool {
    let deadline = tokio::time::Instant::now() + SETTLE;
    while tokio::time::Instant::now() < deadline {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}
