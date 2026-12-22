use std::path::Path;
use std::time::Duration;

use hyprlayer_core::models::goal::{
    GoalCheck, GoalCheckOutcome, GoalDetail, GoalLimits, GoalSource, GoalSpec, GoalStatus,
};
use hyprlayer_core::runtime::goals::{GoalTarget, StartGoalRequest};
use hyprlayer_core::{Harness, SessionEvent};
use hyprlayer_e2e::flows::{create_workstream, onboard_and_import};
use hyprlayer_e2e::goal_stub::{self, control_for};
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json, text};
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::streams::StreamStartOpts;

const IO: Duration = Duration::from_secs(20);
const GOAL_WAIT: Duration = Duration::from_secs(60);
const REAP_WAIT: Duration = Duration::from_secs(10);
const OUTPUT: &str = "E2E_CHECK_OUTPUT";
const EXIT_CODE: i32 = 3;

fn start_child(pid_file: &Path) -> String {
    let pid_file = pid_file.display();
    if cfg!(windows) {
        format!(
            "$p = Start-Process -PassThru -WindowStyle Hidden -FilePath ping -ArgumentList '-n','300','127.0.0.1'; \
             $p.Id | Set-Content -Encoding ascii '{pid_file}';"
        )
    } else {
        format!("sleep 300 & echo $! > '{pid_file}';")
    }
}

fn finishing_check(pid_file: &Path) -> String {
    format!("{} echo {OUTPUT}; exit {EXIT_CODE}", start_child(pid_file))
}

fn hanging_check(pid_file: &Path) -> String {
    let hang = if cfg!(windows) {
        "Start-Sleep -Seconds 300"
    } else {
        "wait"
    };
    format!("{} {hang}", start_child(pid_file))
}

// WHY: Git's `sh` takes its children out of a job that lets it, and its `$!` is not a Windows pid.
fn sh_check(sandbox: &Sandbox, name: &str, pid_file: &Path, then: &str) -> String {
    let pid_file = pid_file.display().to_string().replace('\\', "/");
    let record = if cfg!(windows) {
        "until case \"$(cat /proc/$!/exename)\" in *sleep*) ;; *) false ;; esac; do sleep 0.1; done\ncat /proc/$!/winpid"
    } else {
        "echo $!"
    };
    let script = sandbox.root.join(name);
    std::fs::write(
        &script,
        format!("PATH=\"/usr/bin:$PATH\"\nsleep 300 &\n{{ {record}; }} > '{pid_file}'\n{then}\n"),
    )
    .expect("write the check's script");
    let call = if cfg!(windows) { "& " } else { "" };
    let exit = if cfg!(windows) {
        "; exit $LASTEXITCODE"
    } else {
        ""
    };
    format!(
        "{call}'{}' '{}'{exit}",
        sandbox.sh().display(),
        script.display()
    )
}

fn kill_survivor(pid: Option<u32>) -> bool {
    let running = pid.is_some_and(alive);
    if let Some(pid) = pid.filter(|_| running) {
        force_kill(pid);
    }
    running
}

fn recorded_pid(pid_file: &Path) -> Option<u32> {
    std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| text.trim().parse().ok())
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")))
    } else {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .is_ok_and(|out| out.status.success())
    }
}

fn force_kill(pid: u32) {
    let _ = if cfg!(windows) {
        std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output()
    } else {
        std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .output()
    };
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goal_check_processes() {
    let sandbox = Sandbox::new();
    goal_stub::stage(&sandbox, env!("CARGO_BIN_EXE_goal_claude"));
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let mut j = Journey::new("goal_check_processes", &sandbox);
    let server = Server::start(&sandbox).await;
    let c = server.client();
    let project = onboard_and_import(&mut j, &c, &sandbox, &repo).await;
    let view = create_workstream(&mut j, &c, &project, "Check processes").await;
    let ws = text(&view, "/item/id");

    let (session, _prompt, _stream_id, mut events) = c
        .start_stage_session_stream(
            ws.clone(),
            hyprlayer_core::Stage::General,
            "hello".into(),
            vec![],
            StreamStartOpts {
                harness: Some(Harness::Claude),
                ..Default::default()
            },
        )
        .await
        .expect("start_stage_session");
    let sid = session.id.clone();
    j.alias(&sid, "$SESSION");
    control_for(&sandbox, &sid, "idle-turn", "1");
    j.call(
        &c,
        Request::LaunchAndConverse {
            session_id: sid.clone(),
        },
    )
    .await
    .expect("launch_and_converse");
    let _ = tokio::time::timeout(IO, async {
        while let Some(event) = events.recv().await {
            if matches!(event, SessionEvent::TurnDone { .. }) {
                return;
            }
        }
    })
    .await;
    drop(events);

    j.step("a check that finishes is reported as it ended, and what it left running is left alone");
    let left_pid = sandbox.root.join("finished-child.pid");
    let hung_pid = sandbox.root.join("hung-child.pid");
    let sh_left_pid = sandbox.root.join("finished-sh-child.pid");
    let sh_hung_pid = sandbox.root.join("hung-sh-child.pid");
    let checks = vec![
        command(finishing_check(&left_pid), 30),
        command(hanging_check(&hung_pid), 5),
        command(
            sh_check(
                &sandbox,
                "finishing.sh",
                &sh_left_pid,
                &format!("echo {OUTPUT}; exit {EXIT_CODE}"),
            ),
            30,
        ),
        command(sh_check(&sandbox, "hanging.sh", &sh_hung_pid, "wait"), 5),
    ];
    let started = j
        .call(
            &c,
            Request::StartGoal {
                request: StartGoalRequest {
                    target: GoalTarget::Session {
                        session_id: sid.clone(),
                    },
                    spec: spec(checks),
                },
            },
        )
        .await
        .expect("start_goal");
    let goal_id = started["id"].as_str().expect("the goal's id").to_string();
    j.alias(&goal_id, "$GOAL");
    let detail = wait_goal(&c, &goal_id).await;
    let left_running = kill_survivor(recorded_pid(&left_pid));
    let sh_left_running = kill_survivor(recorded_pid(&sh_left_pid));
    let iteration = detail.iterations.first();
    let result = |n: usize| iteration.and_then(|i| i.results.get(n));
    for (guard, finished, left_running) in [
        (
            "the check failed with its own exit code and output, and its background process still runs",
            result(0),
            left_running,
        ),
        (
            "so does a check that runs a shell script",
            result(2),
            sh_left_running,
        ),
    ] {
        let printed = finished.is_some_and(|r| r.output_tail.contains(OUTPUT));
        let exit_code = finished.and_then(|r| r.exit_code);
        j.guard(
            guard,
            finished.is_some_and(|r| r.outcome == GoalCheckOutcome::Fail)
                && exit_code == Some(EXIT_CODE)
                && printed
                && left_running,
            json!({
                "outcome": finished.map(|r| r.outcome.as_str()),
                "exitCode": exit_code,
                "printed": printed,
                "leftRunning": left_running,
            }),
        );
    }

    j.step("a check that outlives its timeout is cut off");
    let outcome = iteration.and_then(|i| i.outcome);
    let reason = result(1).and_then(|r| r.reason.clone());
    let sh_reason = result(3).and_then(|r| r.reason.clone());
    j.guard(
        "the goal ends on its one iteration, the check errored as timed out",
        detail.goal.status != GoalStatus::Running
            && outcome == Some(GoalCheckOutcome::Error)
            && reason.as_deref() == Some("timed out after 5 s"),
        json!({
            "outcome": outcome.map(GoalCheckOutcome::as_str),
            "reason": reason,
        }),
    );
    j.guard(
        "a check that runs a shell script times out too",
        sh_reason.as_deref() == Some("timed out after 5 s"),
        json!({ "reason": sh_reason }),
    );

    j.step("nothing the check started is left running");
    let children = [recorded_pid(&hung_pid), recorded_pid(&sh_hung_pid)];
    let deadline = tokio::time::Instant::now() + REAP_WAIT;
    while children.iter().flatten().any(|pid| alive(*pid)) && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for (guard, child) in [
        "the process the check started recorded its pid and is gone",
        "so is the one a shell script started",
    ]
    .into_iter()
    .zip(children)
    {
        let survived = kill_survivor(child);
        j.guard(
            guard,
            child.is_some() && !survived,
            json!({ "recordedPid": child.is_some(), "survived": survived }),
        );
    }

    let stopped = server.shutdown(&c).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );
    j.finish();
}

fn command(command: String, timeout_secs: u32) -> GoalCheck {
    GoalCheck::Command {
        command,
        timeout_secs,
        label: None,
        cwd: None,
        phases: vec![],
    }
}

fn spec(checks: Vec<GoalCheck>) -> GoalSpec {
    GoalSpec {
        condition: "E2E_GOAL_CHECK_PROCESSES".into(),
        work_prompt: "Nothing to do.".into(),
        source: GoalSource::Composer,
        source_ref: None,
        source_phase: None,
        checks,
        limits: GoalLimits {
            max_iterations: 1,
            max_cost_usd: Some(10.0),
            max_tokens: None,
            max_active_secs: 3600,
        },
    }
}

async fn wait_goal(client: &RpcClient, goal_id: &str) -> GoalDetail {
    let deadline = tokio::time::Instant::now() + GOAL_WAIT;
    loop {
        let detail = client
            .get_goal(goal_id.to_string())
            .await
            .expect("get_goal");
        if detail.goal.status != GoalStatus::Running || tokio::time::Instant::now() >= deadline {
            return detail;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
