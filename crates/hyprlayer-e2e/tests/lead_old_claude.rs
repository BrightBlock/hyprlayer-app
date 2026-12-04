//! A claude older than `CLAUDE_HOOK_FAILURE_MIN` can't fail its Lead's guard hook closed, so the
//! Lead is refused on it, with the version to update to.
#![cfg(unix)] // windows: goal_claude's sandbox launch is Unix-only here

use hyprlayer_core::models::AgentControlLevel;
use hyprlayer_core::runtime::agent_control::inject::CLAUDE_HOOK_FAILURE_MIN;
use hyprlayer_e2e::agent_stub::set_level;
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::goal_stub;
use hyprlayer_e2e::{json, Journey, Request, Sandbox, Server};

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

    j.step("a Lead on claude 2.1.280 is refused");
    let refused = j
        .call(
            &c,
            Request::MessageLead {
                project_path: project.clone(),
                text: "E2E_LEAD".into(),
            },
        )
        .await
        .expect_err("message_lead on claude 2.1.280");
    let floor = CLAUDE_HOOK_FAILURE_MIN
        .map(|part| part.to_string())
        .join(".");
    let remedy = refused.remedy.clone().unwrap_or_default();
    let launched = sandbox
        .root
        .join("goal-control")
        .read_dir()
        .map_or(0, |dir| dir.flatten().filter(|e| e.path().is_dir()).count());
    j.guard(
        "the refusal is binary_too_old, names both versions, says what to update to, and no claude launched",
        refused.code == "binary_too_old"
            && refused.message.contains("2.1.280")
            && refused.message.contains(&floor)
            && remedy.contains(&format!("version {floor}"))
            && launched == 0,
        json!({
            "code": refused.code,
            "namesFound": refused.message.contains("2.1.280"),
            "namesFloor": refused.message.contains(&floor),
            "remedyNamesFloor": remedy.contains(&format!("version {floor}")),
            "launched": launched,
        }),
    );
    j.finish();
}
