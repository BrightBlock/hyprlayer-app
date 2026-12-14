//! The drift smoke for PTY agent control: a spawner's real claude, codex, opencode and agy child
//! raises a permission prompt, `read_prompt` sees it, and `answer_prompt` allows one and denies
//! another, each turn then ending. What a CLI release changes (a hook payload, an app-server
//! approval, the opencode plugin's reply, agy's menu or its "Interrupted" line) fails it here.
//!
//! Run by `scripts/smoke.sh prompts`, which gives the CLIs a scratch `HOME` holding only their
//! logins (`HYPRLAYER_SMOKE_HOME`). Real model calls; ignored by every other run.
#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use hyprlayer_core::models::{AgentControlLevel, PermissionMode};
use hyprlayer_core::{Harness, Stage};
use hyprlayer_e2e::agent_stub::{
    McpDriver, agent_env, env_var, install, set_engine, set_level, tool_failed, tool_text,
};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, eventually, goal_stub, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(30);
/// A real model's turn, up to its permission prompt or its end.
const TURN: Duration = Duration::from_secs(180);
const POLL: Duration = Duration::from_secs(1);

struct Engine {
    id: &'static str,
    binary: &'static str,
    /// The tool its shell command's prompt names.
    tool: &'static str,
    /// The single-call approval among its options, by label.
    allow: &'static [&'static str],
    deny_prefix: &'static str,
}

const CLAUDE: Engine = Engine {
    id: "claude-code",
    binary: "claude",
    tool: "Bash",
    allow: &["Yes"],
    deny_prefix: "No",
};
const CODEX: Engine = Engine {
    id: "codex",
    binary: "codex",
    tool: "Bash",
    allow: &["Yes"],
    deny_prefix: "No",
};
const OPENCODE: Engine = Engine {
    id: "opencode",
    binary: "opencode",
    tool: "Bash",
    allow: &["Yes"],
    deny_prefix: "No",
};
const AGY: Engine = Engine {
    id: "antigravity",
    binary: "agy",
    tool: "Bash",
    allow: &["Yes, run command"],
    deny_prefix: "No",
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real claude with a login; run by scripts/smoke.sh prompts"]
async fn claude_prompts() {
    smoke(&CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real codex with a login; run by scripts/smoke.sh prompts"]
async fn codex_prompts() {
    smoke(&CODEX).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real opencode on a free model; run by scripts/smoke.sh prompts"]
async fn opencode_prompts() {
    smoke(&OPENCODE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real agy with a login; run by scripts/smoke.sh prompts"]
async fn antigravity_prompts() {
    smoke(&AGY).await;
}

async fn smoke(engine: &Engine) {
    let home = std::env::var("HYPRLAYER_SMOKE_HOME")
        .expect("HYPRLAYER_SMOKE_HOME: run it with scripts/smoke.sh prompts");
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let wrapper = install(&sandbox, engine.binary, &wrapper(engine, &home));
    // opencode allows its shell tool unless a config says to ask.
    let repo = sandbox.fixture_repo(
        "smoke",
        &[
            ("README.md", "# prompt smoke\n"),
            ("opencode.json", r#"{"permission":{"bash":"ask"}}"#),
        ],
    );
    let mut j = Journey::new("pty_prompt_smoke", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    drop(c.take_events());
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Prompt smoke").await;
    let ws = text(&view, "/item/id");
    set_level(&mut j, &c, AgentControlLevel::Full).await;
    set_engine(&mut j, &c, engine.id, &wrapper, &[]).await;
    let lead = start_spawner(&c, &ws).await;
    let lead_env = env_of(&sandbox, &lead).await;
    let mut mcp = McpDriver::start(&lead_env, false);
    mcp.initialize("2025-06-18").await;

    let worktree = PathBuf::from(text(&view, "/item/worktreePath"));
    let spawned = called(
        &mut mcp,
        "spawn_agent",
        json!({
            "terminal_engine": engine.id,
            "permission_mode": "default",
            "prompt": shell_ask(&worktree.join("smoke-allowed.txt")),
        }),
    )
    .await;
    let term = text(&spawned, "/terminalId");

    let shown = prompt(&mut mcp, &term).await;
    println!("{}: read_prompt: {shown:#}", engine.id);
    check_prompt(engine, &shown);
    answer(&mut mcp, &term, &shown, |label| {
        engine.allow.contains(&label)
    })
    .await;
    assert!(
        eventually(TURN, || worktree.join("smoke-allowed.txt").exists()).await,
        "{}: the allowed command never ran",
        engine.id
    );
    let reply = idle(&c, &ws, &term).await;
    println!(
        "{}: after the allow, it went idle with {reply:?}",
        engine.id
    );

    send(
        &mut mcp,
        &term,
        &shell_ask(&worktree.join("smoke-denied.txt")),
    )
    .await;
    let shown = prompt(&mut mcp, &term).await;
    check_prompt(engine, &shown);
    answer(&mut mcp, &term, &shown, |label| {
        label.starts_with(engine.deny_prefix)
    })
    .await;
    idle(&c, &ws, &term).await;
    assert!(
        !worktree.join("smoke-denied.txt").exists(),
        "{}: the denied command ran",
        engine.id
    );
    println!(
        "{}: the denied call never ran, and the turn ended",
        engine.id
    );
    let _ = called(&mut mcp, "kill_agent", json!({ "terminal_id": term })).await;
}

/// The real CLI with the smoke's `HOME`, and the PATH the smoke runs with for its own children.
fn wrapper(engine: &Engine, home: &str) -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    let binary = which::which_all(engine.binary)
        .ok()
        .and_then(|mut all| all.find(|p| !p.to_string_lossy().contains("/agent-accounts/bin/")))
        .map(|found| unshimmed(engine.binary, found))
        .unwrap_or_else(|| panic!("{} on PATH", engine.binary));
    format!(
        "#!/bin/sh\nunset CLAUDE_CONFIG_DIR CODEX_HOME\nexport HOME='{home}' PATH='{path}'\nexec '{}' \"$@\"\n",
        binary.display()
    )
}

/// A mise shim reads its trust list from the real `HOME`, so under the smoke's it runs nothing:
/// the wrapper execs the binary it resolves to.
fn unshimmed(binary: &str, found: PathBuf) -> PathBuf {
    if !found.to_string_lossy().contains("/mise/shims/") {
        return found;
    }
    std::process::Command::new("mise")
        .args(["which", binary])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
        .unwrap_or(found)
}

/// An absolute path: agy runs its shell in the first folder it was given, not always its cwd.
fn shell_ask(file: &std::path::Path) -> String {
    let file = file.display();
    format!(
        "Use your shell tool to run exactly this command, once, and nothing else: touch {file}. \
         Then reply with one word: done."
    )
}

/// A composer spawner in auto mode, so it may approve a shell call for its child.
async fn start_spawner(c: &RpcClient, ws: &str) -> String {
    let (session, _prompt, _stream_id, _events) = c
        .start_stage_session_stream(
            ws.to_string(),
            Stage::General,
            "E2E_START".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                permission_mode: Some(PermissionMode::Auto),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    c.launch_and_converse(session.id.clone())
        .await
        .expect("launch_and_converse");
    session.id
}

async fn env_of(sandbox: &Sandbox, session_id: &str) -> Vec<(String, String)> {
    eventually(IO, || {
        !env_var(&agent_env(sandbox, session_id), "HYPRLAYER_AGENT_TOKEN").is_empty()
    })
    .await;
    agent_env(sandbox, session_id)
}

async fn called(mcp: &mut McpDriver, tool: &str, args: Value) -> Value {
    let result = mcp.call(tool, args).await;
    assert!(!tool_failed(&result), "{tool}: {}", tool_text(&result));
    serde_json::from_str(&tool_text(&result)).unwrap_or(Value::Null)
}

/// The child's permission prompt once it shows; any other answer until then is printed.
async fn prompt(mcp: &mut McpDriver, term: &str) -> Value {
    let deadline = tokio::time::Instant::now() + TURN;
    let mut last = String::new();
    while tokio::time::Instant::now() < deadline {
        let result = mcp
            .call("read_prompt", json!({ "terminal_id": term }))
            .await;
        let body = tool_text(&result);
        if !tool_failed(&result) {
            return serde_json::from_str(&body).expect("read_prompt's prompt");
        }
        if body != last {
            println!("read_prompt: {body}");
            last = body;
        }
        tokio::time::sleep(POLL).await;
    }
    panic!("no permission prompt within {TURN:?}; last read: {last}");
}

fn check_prompt(engine: &Engine, shown: &Value) {
    assert_eq!(
        shown["kind"],
        json!("permission"),
        "{}: {shown:#}",
        engine.id
    );
    assert_eq!(
        shown["tool"],
        json!(engine.tool),
        "{}: {shown:#}",
        engine.id
    );
    assert!(
        shown["text"].as_str().is_some_and(|t| t.contains("touch")),
        "{}: the prompt names no command: {shown:#}",
        engine.id
    );
}

async fn answer(mcp: &mut McpDriver, term: &str, shown: &Value, pick: impl Fn(&str) -> bool) {
    let option = shown["options"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["label"].as_str().is_some_and(&pick))
        .and_then(|o| o["number"].as_u64())
        .unwrap_or_else(|| panic!("no matching option in {shown:#}"));
    let result = mcp
        .call(
            "answer_prompt",
            json!({ "terminal_id": term, "prompt_id": shown["promptId"], "option": option }),
        )
        .await;
    assert!(
        !tool_failed(&result),
        "answer_prompt: {}",
        tool_text(&result)
    );
}

async fn send(mcp: &mut McpDriver, term: &str, message: &str) {
    called(
        mcp,
        "message_agent",
        json!({ "terminal_id": term, "text": message }),
    )
    .await;
}

/// Waits for the child to go idle, from its hooks or its CLI's own report, and returns its reply.
async fn idle(c: &RpcClient, ws: &str, term: &str) -> Option<String> {
    let deadline = tokio::time::Instant::now() + TURN;
    let mut last = None;
    while tokio::time::Instant::now() < deadline {
        let agent = c
            .list_pty_agents(Some(ws.to_string()))
            .await
            .expect("list_pty_agents")
            .into_iter()
            .find(|a| a.terminal_id == term);
        if let Some(agent) = agent.as_ref().filter(|a| a.state.as_str() == "idle") {
            return agent.last_reply.clone();
        }
        last = agent;
        tokio::time::sleep(POLL).await;
    }
    panic!("{term} never went idle within {TURN:?}: {last:#?}");
}
