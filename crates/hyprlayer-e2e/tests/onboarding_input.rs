//! Onboarding input that would resolve against the daemon's working directory
//! is refused before anything is written.

use std::path::Path;

use hyprlayer_core::runtime::projects::ThoughtsSource;
use hyprlayer_e2e::{Journey, Request, Sandbox, Server, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn onboarding_refuses_input_that_escapes_the_profile() {
    let sandbox = Sandbox::new();
    let seed = sandbox.fixture_repo("seed-thoughts", &[("README.md", "# thoughts\n")]);
    let drive = drive_letter(&sandbox);
    let settings_path = sandbox.app_config.join("settings.json");
    let mut settings = sandbox.read_json(&settings_path);
    settings["worktreeRoot"] = json!(format!("~/{drive}:wt"));
    settings["reposRoot"] = json!(format!("~/{drive}:repos"));
    std::fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&settings).expect("encode settings"),
    )
    .expect("seed drive-shaped storage paths");
    let mut j = Journey::new("onboarding_input", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let cwd_before = sandbox.listing(&sandbox.cwd);
    let untouched = sandbox.home.join("untouched");

    j.step("refuse bad input");
    let cases = [
        (
            "a blank create path",
            "e2e",
            ThoughtsSource::Create {
                path: String::new(),
            },
        ),
        (
            "a whitespace create path",
            "e2e",
            ThoughtsSource::Create { path: "   ".into() },
        ),
        (
            "a relative create path",
            "e2e",
            ThoughtsSource::Create {
                path: "thoughts".into(),
            },
        ),
        (
            "a blank disk path",
            "e2e",
            ThoughtsSource::Disk {
                path: String::new(),
            },
        ),
        (
            "a relative disk path",
            "e2e",
            ThoughtsSource::Disk { path: ".".into() },
        ),
        (
            "a relative clone location",
            "e2e",
            ThoughtsSource::Clone {
                url: seed.display().to_string(),
                location: Some("cloned".into()),
            },
        ),
        (
            "a blank user",
            "  ",
            ThoughtsSource::Create {
                path: untouched.display().to_string(),
            },
        ),
    ];
    for (label, user, source) in cases {
        let outcome = j
            .call(
                &client,
                Request::InitThoughtsRepo {
                    user: user.into(),
                    source,
                },
            )
            .await;
        let evidence = match &outcome {
            Err(e) => json!({ "code": e.code, "message": e.message }),
            Ok(_) => json!({ "accepted": true }),
        };
        j.guard(
            &format!("onboarding refuses {label}"),
            outcome.is_err(),
            evidence,
        );
    }

    j.step("a ~ storage path never leaves the home");
    let worktrees = client.worktree_root().await.expect("worktree_root");
    let repos = client
        .get_bootstrap()
        .await
        .expect("get_bootstrap")
        .default_repos_root;
    let full = |path: &str| Path::new(path).is_absolute();
    j.guard(
        "a drive-shaped part after ~ never makes a relative worktree or clone root",
        full(&worktrees) && full(&repos),
        json!({ "worktreeRootFull": full(&worktrees), "reposRootFull": full(&repos) }),
    );
    let mut moved = client.get_app_settings().await.expect("get_app_settings");
    moved.worktree_root = Some(format!("~/{drive}:moved"));
    let saved = client.set_app_settings(moved).await;
    let refused = saved
        .as_ref()
        .is_err_and(|e| e.code == "invalid_path" && e.message.contains("names a drive"));
    j.guard(
        "saving one is refused with invalid_path, naming the drive, where it would leave the home (Windows)",
        refused == cfg!(windows),
        json!({ "refusedWhereItLeavesHome": refused == cfg!(windows) }),
    );

    j.step("leave no trace");
    let cwd_after = sandbox.listing(&sandbox.cwd);
    j.guard(
        "the daemon's working directory is untouched",
        cwd_after == cwd_before,
        json!({ "before": cwd_before, "after": cwd_after }),
    );
    j.guard(
        "a refused request creates nothing at its path",
        !untouched.exists(),
        json!({ "exists": untouched.exists() }),
    );
    let thoughts = sandbox.read_json(&sandbox.cli_config())["thoughts"].clone();
    j.guard(
        "the CLI config gains no thoughts section",
        thoughts.is_null(),
        json!({ "thoughts": thoughts }),
    );

    j.step("accept good input");
    let accepted = j
        .call(
            &client,
            Request::InitThoughtsRepo {
                user: "e2e".into(),
                source: ThoughtsSource::Create {
                    path: "~/thoughts".into(),
                },
            },
        )
        .await;
    let repo = sandbox.home.join("thoughts");
    let config = sandbox.read_json(&sandbox.cli_config());
    let recorded = config["thoughts"]["backend"]["thoughtsRepo"].clone();
    j.guard(
        "a ~ path resolves under the profile's home",
        accepted.is_ok() && repo.join(".git").exists() && recorded == json!(repo),
        json!({
            "accepted": accepted.is_ok(),
            "thoughtsRepo": recorded,
            "user": config["thoughts"]["user"],
        }),
    );

    j.step("shutdown");
    let stopped = server.shutdown(&client).await;
    j.guard(
        "shutdown stops the server cleanly",
        stopped.status.success() && !stopped.still_listening,
        json!({ "exit": stopped.status.code(), "listening": stopped.still_listening }),
    );

    j.finish();
}

/// WHY: on Windows `~/X:wt` with the sandbox's own drive resolves, if the home is dropped, against the daemon's cwd.
fn drive_letter(sandbox: &Sandbox) -> char {
    sandbox
        .root
        .to_string_lossy()
        .chars()
        .next()
        .filter(|c| cfg!(windows) && c.is_ascii_alphabetic())
        .unwrap_or('C')
}
