//! A claude older than 2.1.281 can't read `--agents` from a file, so its Lead gets the role
//! inline, as before. (On Windows an inline role too long for cmd.exe is refused instead.)
#![cfg(unix)] // windows: goal_claude's sandbox launch is Unix-only here

use std::time::Duration;

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::SessionEvent;
use hyprlayer_e2e::agent_stub::set_level;
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{eventually, json, Journey, Request, Sandbox, Server};

const IO: Duration = Duration::from_secs(30);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lead_old_claude() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    goal_stub::control(&sandbox, "version", "2.1.280 (Claude Code)\n");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("lead_old_claude", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    set_level(&mut j, &c, AgentControlLevel::Full).await;

    j.step("the Lead starts on claude 2.1.280");
    let lead = j
        .call(
            &c,
            Request::MessageLead {
                project_path: project.clone(),
                text: "E2E_LEAD".into(),
            },
        )
        .await
        .expect("message_lead");
    let lead = lead.as_str().unwrap_or_default().to_string();
    j.alias(&lead, "$LEAD");
    let log = sandbox
        .root
        .join("goal-control")
        .join(&lead)
        .join("argv.log");
    eventually(IO, || log.is_file()).await;
    let launch = std::fs::read_to_string(&log).unwrap_or_default();
    let agents = launch
        .split_once("--agents ")
        .map(|(_, rest)| rest.split(" --agent ").next().unwrap_or_default())
        .unwrap_or_default();
    let mut replied = false;
    let deadline = tokio::time::Instant::now() + IO;
    while !replied && tokio::time::Instant::now() < deadline {
        let log = c
            .get_session_log(lead.clone())
            .await
            .expect("get_session_log");
        replied = log
            .iter()
            .any(|e| matches!(e.event, SessionEvent::TurnDone { .. }));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    j.guard(
        "its --agents is the inline JSON, the Lead's prompt in it, and the session runs",
        agents.starts_with('{') && agents.contains("You are the Lead Engineer") && replied,
        json!({
            "inline": agents.starts_with('{'),
            "promptInline": agents.contains("You are the Lead Engineer"),
            "replied": replied,
        }),
    );
    j.finish();
}
