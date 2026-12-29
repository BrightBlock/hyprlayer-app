use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyprlayer_core::models::PtyLaunchSession;
use hyprlayer_e2e::agent_stub::{PTY_CLAUDE, appears, install, launch_log, launch_pty, set_engine};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, server_binary, text};
use hyprlayer_proto::WireError;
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

const HELD_ARCHIVE: &str = if cfg!(windows) {
    r#"[scripts]
archive = 'New-Item -ItemType File -Force -Path "$env:HOME/archive-began" | Out-Null; while (-not (Test-Path "$env:HOME/archive-exit")) { Start-Sleep -Milliseconds 100 }; exit [int](Get-Content "$env:HOME/archive-exit")'
"#
} else {
    r#"[scripts]
archive = 'touch "$HOME/archive-began"; until [ -e "$HOME/archive-exit" ]; do sleep 0.1; done; exit "$(cat "$HOME/archive-exit")"'
"#
};
const QUEUED: Duration = Duration::from_secs(2);
const SETTLED: Duration = Duration::from_secs(40);

type Answer<T> = Option<Result<T, String>>;

fn refused<T>(answer: &Answer<T>, why: &str) -> bool {
    matches!(answer, Some(Err(said)) if said.contains(why))
}

struct Asked<T>(tokio::task::JoinHandle<Result<T, WireError>>);

impl<T: Send + 'static> Asked<T> {
    fn new(call: impl Future<Output = Result<T, WireError>> + Send + 'static) -> Self {
        Self(tokio::spawn(call))
    }

    async fn answer(self) -> Answer<T> {
        tokio::time::timeout(SETTLED, self.0)
            .await
            .ok()
            .map(|joined| joined.expect("the call ran").map_err(|e| e.message))
    }
}

struct Archive {
    began: PathBuf,
    exit: PathBuf,
    asked: Asked<()>,
}

impl Archive {
    async fn begin(sandbox: &Sandbox, client: &Arc<RpcClient>, workstream: &str) -> Self {
        let client = client.clone();
        let request = Request::ArchiveWorkstream {
            id: workstream.to_string(),
            skip_scripts: false,
        };
        let archive = Self {
            began: sandbox.home.join("archive-began"),
            exit: sandbox.home.join("archive-exit"),
            asked: Asked::new(async move { client.call(request).await.map(drop) }),
        };
        let began = hyprlayer_e2e::eventually(EXITED, || archive.began.exists()).await;
        assert!(began, "the archive script starts");
        archive
    }

    async fn end(self, exit: &str) -> Answer<()> {
        let written = self.exit.with_extension("part");
        std::fs::write(&written, exit).expect("write the script's exit code");
        std::fs::rename(&written, &self.exit).expect("let the script exit");
        let answer = self.asked.answer().await;
        for flag in [&self.began, &self.exit] {
            std::fs::remove_file(flag).expect("clear the script's flags");
        }
        answer
    }
}

struct Agent {
    workstream: String,
    worktree: PathBuf,
    terminal: String,
    conversation: String,
}

async fn open_project(j: &mut Journey, sandbox: &Sandbox, client: &RpcClient) -> String {
    let engine = install(sandbox, "pty-claude", PTY_CLAUDE);
    let repo = sandbox.fixture_repo("demo", &[(".hyprlayer/settings.toml", HELD_ARCHIVE)]);
    let project = onboard_and_import(j, client, sandbox, &repo).await;
    set_engine(j, client, "claude-code", &engine, &[]).await;
    project
}

async fn open_agent(
    j: &mut Journey,
    sandbox: &Sandbox,
    client: &RpcClient,
    project: &str,
    title: &str,
) -> Agent {
    let view = create_workstream(j, client, project, title).await;
    let workstream = text(&view, "/item/id");
    let (launched, _events) = launch_pty(client, &workstream, "claude-code").await;
    let ran = appears(&launch_log(sandbox, &launched.terminal_id).join("pid")).await;
    assert!(ran, "the agent starts");
    Agent {
        worktree: Path::new(&text(&view, "/item/worktreePath")).to_path_buf(),
        workstream,
        terminal: launched.terminal_id,
        conversation: launched
            .provider_session_id
            .expect("the agent's conversation"),
    }
}

fn ask_relaunch(client: &Arc<RpcClient>, agent: &Agent) -> Asked<String> {
    let (client, workstream) = (client.clone(), agent.workstream.clone());
    let session = PtyLaunchSession {
        session_id: Some(agent.conversation.clone()),
        resume: true,
        bypass: false,
        model: None,
        permission_mode: None,
        effort: None,
        first_prompt: None,
        stage: None,
    };
    Asked::new(async move {
        client
            .pty_launch_stream(workstream, "claude-code".into(), session, 80, 24)
            .await
            .map(|(launched, ..)| launched.terminal_id)
    })
}

fn ask_restart(client: &Arc<RpcClient>, agent: &Agent) -> Asked<()> {
    let (client, terminal) = (client.clone(), agent.terminal.clone());
    Asked::new(async move { client.restart_pty_agent(terminal).await })
}

async fn running(client: &RpcClient, agent: &Agent) -> Vec<String> {
    client
        .list_pty_agents(Some(agent.workstream.clone()))
        .await
        .expect("list_pty_agents")
        .into_iter()
        .filter(|a| a.provider_session_id.as_ref() == Some(&agent.conversation))
        .map(|a| a.terminal_id)
        .collect()
}

async fn comes_back(client: &RpcClient, agent: &Agent) -> bool {
    let deadline = Instant::now() + SETTLED;
    while running(client, agent).await.is_empty() {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_crosses_a_relaunch() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("restart_crosses_a_relaunch", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = open_project(&mut j, &sandbox, &client).await;
    let agent = open_agent(&mut j, &sandbox, &client, &project, "Crossed").await;

    j.step(
        "a tab's relaunch and a Restart of one agent both wait on an archive, whose script fails",
    );
    let archive = Archive::begin(&sandbox, &client, &agent.workstream).await;
    let relaunch = ask_relaunch(&client, &agent);
    tokio::time::sleep(QUEUED).await;
    let restart = ask_restart(&client, &agent);
    tokio::time::sleep(QUEUED).await;
    let archived = archive.end("1").await;
    let (relaunched, restarted) = tokio::join!(relaunch.answer(), restart.answer());
    j.guard(
        "the archive, the relaunch and the Restart all answer",
        archived.is_some() && relaunched.is_some() && restarted.is_some(),
        json!({ "archive": archived.is_some(), "relaunch": relaunched.is_some(), "restart": restarted.is_some() }),
    );
    let agents = running(&client, &agent).await;
    let terminal = relaunched.and_then(Result::ok).unwrap_or_default();
    j.guard(
        "the relaunch has the conversation, and the Restart of the agent it replaced is refused",
        agents == [terminal.clone()]
            && refused(&restarted, "that agent keeps no conversation to restart"),
        json!({ "agents": agents.len(), "restart": restarted.and_then(Result::err) }),
    );

    j.step("two tabs relaunch the agent at once");
    let agent = Agent { terminal, ..agent };
    let archive = Archive::begin(&sandbox, &client, &agent.workstream).await;
    let relaunches = [ask_relaunch(&client, &agent), ask_relaunch(&client, &agent)];
    tokio::time::sleep(QUEUED).await;
    archive.end("1").await;
    let [one, other] = relaunches;
    let (one, other) = tokio::join!(one.answer(), other.answer());
    let agents = running(&client, &agent).await;
    let launched: Vec<String> = [one, other]
        .into_iter()
        .filter_map(|answer| answer.and_then(Result::ok))
        .collect();
    j.guard(
        "both answer, and one agent runs on the conversation",
        launched.len() == 2 && agents.len() == 1 && launched.contains(&agents[0]),
        json!({ "launched": launched.len(), "agents": agents.len() }),
    );
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_after_a_failed_archive() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("restart_after_a_failed_archive", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = open_project(&mut j, &sandbox, &client).await;
    let agent = open_agent(&mut j, &sandbox, &client, &project, "Rolled back").await;
    sandbox.git(&agent.worktree, &["worktree", "lock", "."]);

    j.step("a tab's relaunch, then a Restart, wait on an archive that ends the agent and fails");
    let archive = Archive::begin(&sandbox, &client, &agent.workstream).await;
    let relaunch = ask_relaunch(&client, &agent);
    tokio::time::sleep(QUEUED).await;
    let restart = ask_restart(&client, &agent);
    tokio::time::sleep(QUEUED).await;
    let archived = archive.end("0").await;
    let (relaunched, restarted) = tokio::join!(relaunch.answer(), restart.answer());
    let agents = running(&client, &agent).await;
    let terminal = relaunched.and_then(Result::ok).unwrap_or_default();
    j.guard(
        "the archive fails, and one agent runs on the conversation: the relaunch's",
        archived.is_some_and(|a| a.is_err()) && agents == [terminal.clone()],
        json!({ "agents": agents.len() }),
    );
    j.guard(
        "the Restart is refused",
        refused(&restarted, "that agent keeps no conversation to restart"),
        json!({ "restart": restarted.and_then(Result::err) }),
    );

    j.step("a Restart alone waits on an archive that ends its agent and fails");
    let agent = Agent { terminal, ..agent };
    let archive = Archive::begin(&sandbox, &client, &agent.workstream).await;
    let restart = ask_restart(&client, &agent);
    tokio::time::sleep(QUEUED).await;
    let archived = archive.end("0").await;
    let restarted = restart.answer().await;
    let agents = running(&client, &agent).await;
    j.guard(
        "the Restart says why it is refused, and starts nothing",
        archived.is_some_and(|a| a.is_err())
            && refused(&restarted, "an archive of its workstream ended it")
            && agents.is_empty(),
        json!({ "restart": restarted.and_then(Result::err), "agents": agents.len() }),
    );
    let relaunched = ask_relaunch(&client, &agent).answer().await;
    let agents = running(&client, &agent).await;
    j.guard(
        "a relaunch then brings the conversation back",
        relaunched
            .and_then(Result::ok)
            .is_some_and(|terminal| agents == [terminal]),
        json!({ "agents": agents.len() }),
    );
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_past_a_stuck_agent() {
    let sandbox = Sandbox::new();
    let mut j = Journey::new("restart_past_a_stuck_agent", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let project = open_project(&mut j, &sandbox, &client).await;
    let mut agents = [
        open_agent(&mut j, &sandbox, &client, &project, "One").await,
        open_agent(&mut j, &sandbox, &client, &project, "Other").await,
    ];
    // WHY: the server reads its stored agents in terminal id order, so the stuck one comes first.
    agents.sort_by(|a, b| a.terminal.cmp(&b.terminal));
    let [stuck, free] = agents;
    assert!(server.shutdown(&client).await.status.success());

    j.step("a restarted server brings its agents back while an archive holds the first one up");
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let archive = Archive::begin(&sandbox, &client, &stuck.workstream).await;
    client
        .call(Request::SetEnvOverlay {
            vars: BTreeMap::from([("LANG".to_string(), "C.UTF-8".to_string())]),
        })
        .await
        .expect("set_env_overlay");
    let back = comes_back(&client, &free).await;
    let held = running(&client, &stuck).await.is_empty();
    j.guard(
        "the other agent comes back meanwhile",
        back && held,
        json!({ "otherBack": back, "firstStillWaits": held }),
    );
    let archived = archive.end("1").await;
    let back = comes_back(&client, &stuck).await;
    j.guard(
        "the first comes back once the archive has failed",
        archived.is_some_and(|a| a.is_err()) && back,
        json!({ "back": back }),
    );
    j.finish();
}
