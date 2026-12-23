use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, server_binary};
use hyprlayer_server::client::{RpcClient, TerminalStream};

use crate::sync_on_stop::{RELEASED_LOCK_BUDGET, lock_freed, respawn, socket_gone};

// WHY: on Unix each open shell is hung up before it is killed, and ending them one at a time took
// longer than a released desktop's spawns wait. Windows has no hang-up grace, and each PowerShell is heavy.
const SHELLS: usize = match cfg!(windows) {
    true => 5,
    false => 50,
};
const SHELL: &str = match cfg!(windows) {
    true => "Start-Sleep 600",
    false => "sleep 600",
};
const EXITED: Duration = Duration::from_secs(30);
// WHY: past the relay's own 30 s wait for a server to listen, so its failure, not this, ends a try.
const RELAYED: Duration = Duration::from_secs(45);

async fn open_shells(j: &mut Journey, client: &RpcClient) -> Vec<TerminalStream> {
    j.step("the server runs many open shells");
    let mut streams = Vec::with_capacity(SHELLS);
    for _ in 0..SHELLS {
        let (_, _, stream) = client
            .spawn_shell_terminal_stream(SHELL.into(), 80, 24)
            .await
            .expect("spawn a shell");
        streams.push(stream);
    }
    j.guard(
        "every shell starts",
        streams.len() == SHELLS,
        json!({ "allStarted": streams.len() == SHELLS }),
    );
    streams
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_with_open_shells() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("restart_with_open_shells", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let client = server.client();
    let _shells = open_shells(&mut j, &client).await;

    j.step("a released desktop restarts the server");
    let socket = server.socket().to_path_buf();
    let asked = Instant::now();
    client.request_shutdown().await.expect("request a shutdown");
    let gone = socket_gone(&socket).await;
    let gone_at = asked.elapsed();
    let freed_after = lock_freed(&sandbox.app_data.join(".runtime.lock")).await;
    let (respawned, outcomes) = respawn(&sandbox).await;
    let exited = server.exited(EXITED).await.is_some();
    println!(
        "restart_with_open_shells: socket gone after {gone_at:?}, lock freed {freed_after:?} \
         later (budget {RELEASED_LOCK_BUDGET:?}), spawns {outcomes:?}"
    );
    j.guard(
        "the socket goes within a released desktop's wait, and the profile lock frees before its last spawn",
        gone && freed_after.is_some(),
        json!({ "socketGone": gone, "lockFreedInBudget": freed_after.is_some() }),
    );
    j.guard(
        "a spawn serves the profile, and the stopped server exits",
        respawned.is_some() && exited,
        json!({ "served": respawned.is_some(), "exited": exited }),
    );
    if let Some(respawned) = respawned {
        let client = respawned.client();
        assert!(
            client.call(Request::ListAllWorkstreams {}).await.is_ok(),
            "the respawned server answers"
        );
        let stopped = respawned.shutdown(&client).await;
        assert!(stopped.status.success(), "the respawned server stops");
    }
    j.finish();
}

// WHY: a stopping server can keep the profile lock after its socket goes, whatever makes its stop
// slow; holding the lock here stands in for that, until the relay's first server has lost it.
async fn take_lock(sandbox: &Sandbox) -> std::fs::File {
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .open(sandbox.app_data.join(".runtime.lock"))
        .expect("open the profile lock");
    let started = Instant::now();
    while lock.try_lock().is_err() {
        assert!(
            started.elapsed() < EXITED,
            "the stopped server frees the profile lock"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    lock
}

async fn release_once_lost(lock: std::fs::File, stderr: PathBuf) -> bool {
    let started = Instant::now();
    let lost = loop {
        if std::fs::read_to_string(&stderr)
            .unwrap_or_default()
            .contains("runtime_in_use")
        {
            break true;
        }
        if started.elapsed() > RELAYED {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(lock);
    lost
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_restart_while_lock_held() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("relay_restart_while_lock_held", &sandbox);
    let mut server = Server::start(&sandbox).await;
    let client = server.client();

    j.step("a desktop on another machine restarts the server through a relay while the stopped one holds the profile");
    let socket = server.socket().to_path_buf();
    client.request_shutdown().await.expect("request a shutdown");
    let gone = socket_gone(&socket).await;
    let exited = server.exited(EXITED).await.is_some();
    let lock = take_lock(&sandbox).await;
    let relay_log = sandbox.logs.join("relay-stderr.log");
    let mut relay = tokio::process::Command::new(server_binary())
        .arg("relay")
        .env_clear()
        .envs(sandbox.server_env())
        .current_dir(&sandbox.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&relay_log).expect("create the relay's log"))
        .kill_on_drop(true)
        .spawn()
        .expect("spawn the relay");
    let holding = tokio::spawn(release_once_lost(
        lock,
        sandbox.logs.join("hyprlayer-stderr.log"),
    ));
    let relayed_at = Instant::now();
    let io = tokio::io::join(
        relay.stdout.take().expect("the relay's stdout"),
        relay.stdin.take().expect("the relay's stdin"),
    );
    let relayed: Option<Arc<RpcClient>> = tokio::time::timeout(RELAYED, RpcClient::connect(io))
        .await
        .ok()
        .and_then(Result::ok);
    let answered = match &relayed {
        Some(client) => client.call(Request::ListAllWorkstreams {}).await.is_ok(),
        None => false,
    };
    let lost = holding.await.expect("hold the profile lock");
    println!(
        "relay_restart_while_lock_held: relay {} after {:?}; it said: {}",
        if answered { "served" } else { "failed" },
        relayed_at.elapsed(),
        std::fs::read_to_string(&relay_log)
            .unwrap_or_default()
            .trim(),
    );
    j.guard(
        "the relay's first server finds the profile in use, and the relay starts another that serves it once it is free",
        gone && exited && lost && answered,
        json!({ "socketGone": gone, "exited": exited, "firstLost": lost, "served": answered }),
    );
    if let Some(relayed) = relayed {
        relayed
            .request_shutdown()
            .await
            .expect("stop the relay's server");
        assert!(
            socket_gone(&socket).await,
            "the relay's server stops on request"
        );
    }
    j.finish();
}
