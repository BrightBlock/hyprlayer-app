use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hyprlayer_core::WorktreeMode;
use hyprlayer_core::models::{CreateStep, RuntimeEvent};
use hyprlayer_core::repos::Scaffold;
use hyprlayer_core::runtime::projects::CreateProjectRequest;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};
use hyprlayer_server::events::TARGETED_EVENTS;

const SETTLE: Duration = Duration::from_secs(30);

struct RacyCli {
    state_dir: PathBuf,
}

impl RacyCli {
    fn install(sandbox: &mut Sandbox) -> Self {
        let state_dir = sandbox.root.join("racy-cli");
        std::fs::create_dir_all(&state_dir).expect("create racy-cli dir");
        let dest = sandbox
            .root
            .join("racy-bin")
            .join(format!("hyprlayer{}", std::env::consts::EXE_SUFFIX));
        std::fs::create_dir_all(dest.parent().expect("racy-bin")).expect("create racy-bin");
        let source = PathBuf::from(env!("CARGO_BIN_EXE_racy_cli"));
        hyprlayer_core::process::copy_executable(&source, &dest).expect("copy racy_cli");

        sandbox.pin_cli(&dest);
        sandbox.set_env("RACY_CLI_DIR", state_dir.as_os_str());
        sandbox.set_env("RACY_CLI_CONFIG", sandbox.cli_config().as_os_str());
        sandbox.set_env("HYPRLAYER_CLI_CONFIG_WAIT_SECS", "2");
        sandbox.set_env("HYPRLAYER_CLI_SYNC_LOCK_SECS", "1");

        Self { state_dir }
    }

    fn set_file(&self, name: &str, value: Option<&str>) {
        let path = self.state_dir.join(name);
        match value {
            Some(v) => std::fs::write(&path, v).expect("write state file"),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn set_flag(&self, name: &str, on: bool) {
        self.set_file(name, on.then_some("1\n"));
    }

    fn clear_logs(&self) {
        let _ = std::fs::remove_file(self.state_dir.join("events.log"));
        let _ = std::fs::remove_file(self.state_dir.join("log.txt"));
    }

    fn events(&self) -> Vec<String> {
        std::fs::read_to_string(self.state_dir.join("events.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn log_lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.state_dir.join("log.txt"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

async fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pred()
}

fn cli_config(sandbox: &Sandbox) -> Value {
    let raw = std::fs::read_to_string(sandbox.cli_config()).expect("read cli config");
    serde_json::from_str(&raw).expect("parse cli config")
}

fn is_mapped(sandbox: &Sandbox, path: &Path) -> bool {
    let canonical = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cfg = cli_config(sandbox);
    let Some(mappings) = cfg
        .get("thoughts")
        .and_then(|t| t.get("repoMappings"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    mappings.contains_key(&path.display().to_string())
        || mappings.contains_key(&canonical.display().to_string())
}

fn agents_installed_version(sandbox: &Sandbox) -> Option<String> {
    cli_config(sandbox)
        .get("agentsInstalledVersion")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn write_fresh_thoughts_config(sandbox: &Sandbox) {
    let thoughts = sandbox.root.join("notes-repo");
    std::fs::create_dir_all(thoughts.join("repos")).expect("create notes repos dir");
    std::fs::create_dir_all(thoughts.join("global")).expect("create notes global dir");
    sandbox.git(&thoughts, &["init", "--quiet"]);
    sandbox.git(&thoughts, &["config", "user.name", "e2e"]);
    sandbox.git(&thoughts, &["config", "user.email", "e2e@example.test"]);
    sandbox.git(
        &thoughts,
        &["commit", "--allow-empty", "--quiet", "-m", "init"],
    );

    let cfg_path = sandbox.cli_config();
    std::fs::create_dir_all(cfg_path.parent().expect("config parent")).expect("create config dir");
    let cfg = json!({
        "version": 4,
        "disableUpdateCheck": true,
        "autoUpdate": false,
        "thoughts": {
            "user": "e2e",
            "backend": {
                "kind": "git",
                "thoughtsRepo": thoughts.display().to_string(),
                "reposDir": "repos",
                "globalDir": "global"
            },
            "repoMappings": {},
            "profiles": {}
        }
    });
    std::fs::write(
        &cfg_path,
        serde_json::to_vec_pretty(&cfg).expect("encode cli config"),
    )
    .expect("write cli config");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_config_serialization() {
    let mut sandbox = Sandbox::new();
    let cli = RacyCli::install(&mut sandbox);
    write_fresh_thoughts_config(&sandbox);

    let repo_during = sandbox.fixture_repo("during", &[("README.md", "# during\n")]);
    let repo_during_sync = sandbox.fixture_repo("during-sync", &[("README.md", "# sync\n")]);
    let repo_a = sandbox.fixture_repo("proj-a", &[("README.md", "# a\n")]);
    let repo_b = sandbox.fixture_repo("proj-b", &[("README.md", "# b\n")]);
    let repo_after_fail = sandbox.fixture_repo("after-fail", &[("README.md", "# fail\n")]);
    let repo_restart = sandbox.fixture_repo("after-restart", &[("README.md", "# restart\n")]);
    let repo_ext_recover = sandbox.fixture_repo("ext-recover", &[("README.md", "# recover\n")]);
    let repo_ext_fail = sandbox.fixture_repo("ext-fail", &[("README.md", "# ext-fail\n")]);

    let mut j = Journey::new("cli_config_serialization", &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let _ = client
        .announce_client(
            "e2e-cli-config".into(),
            "e2e-device".into(),
            TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        )
        .await;
    let mut events_rx = client.take_events().expect("take runtime events");

    j.step("project added during slow agent reinstall waits past the background cap, keeps its mapping, and read-only status stays fast");
    cli.clear_logs();
    cli.set_file("reinstall_delay_ms.txt", Some("2600"));
    let c_reinstall = server.client();
    let c_import = server.client();
    let c_status = server.client();
    let reinstall_task = tokio::spawn(async move { c_reinstall.update_agent_bundle().await });
    assert!(
        wait_until(SETTLE, || {
            cli.events().iter().any(|e| e == "reinstall:start")
        })
        .await,
        "reinstall started"
    );
    let status_t0 = Instant::now();
    let status_res = c_status.get_setup_status().await;
    let status_fast = status_res.is_ok()
        && status_t0.elapsed() < Duration::from_millis(800)
        && !cli.events().iter().any(|e| e == "reinstall:end");
    let import_res = c_import
        .import_project(
            sandbox.as_given(&repo_during).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await;
    let reinstall_res = reinstall_task.await.expect("join reinstall");
    cli.set_file("reinstall_delay_ms.txt", None);

    let mut saw_waiting_agent_files = false;
    let mut saw_waiting_cleared = false;
    while let Ok(ev) = events_rx.try_recv() {
        if let RuntimeEvent::ProjectAddWaiting { activity } = ev {
            match activity.as_deref() {
                Some(label) if label.contains("agent files") => saw_waiting_agent_files = true,
                None => saw_waiting_cleared = true,
                _ => {}
            }
        }
    }

    let project_during = import_res
        .as_ref()
        .map(|p| p.path.clone())
        .unwrap_or_default();
    let mapped_during = is_mapped(&sandbox, &repo_during);
    let bundle_kept = agents_installed_version(&sandbox).as_deref() == Some("1.6.7");
    let ws_after_during = if import_res.is_ok() {
        client
            .create_workstream(
                project_during.clone(),
                "After install".into(),
                None,
                WorktreeMode::Inplace,
                Some("main".into()),
                None,
            )
            .await
            .is_ok()
    } else {
        false
    };
    j.guard(
        "read-only status does not wait, project add announces wait and survives slow reinstall, and workstream starts",
        status_fast
            && saw_waiting_agent_files
            && saw_waiting_cleared
            && reinstall_res.is_ok()
            && import_res.is_ok()
            && mapped_during
            && bundle_kept
            && ws_after_during,
        json!({
            "statusFast": status_fast,
            "sawWaitingAgentFiles": saw_waiting_agent_files,
            "sawWaitingCleared": saw_waiting_cleared,
            "reinstallOk": reinstall_res.is_ok(),
            "importOk": import_res.is_ok(),
            "mappedDuring": mapped_during,
            "bundleKept": bundle_kept,
            "workstreamStarted": ws_after_during,
        }),
    );

    j.step(
        "two concurrent project adds and an overlapping agent reinstall all keep their mappings",
    );
    cli.clear_logs();
    cli.set_file("thoughts_init_delay_ms.txt", Some("250"));
    cli.set_file("reinstall_delay_ms.txt", Some("350"));
    let (c_a, c_b, c_r) = (server.client(), server.client(), server.client());
    let (res_a, res_b, res_r) = tokio::join!(
        c_a.import_project(
            sandbox.as_given(&repo_a).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ),
        c_b.import_project(
            sandbox.as_given(&repo_b).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ),
        c_r.update_agent_bundle(),
    );
    cli.set_file("thoughts_init_delay_ms.txt", None);
    cli.set_file("reinstall_delay_ms.txt", None);
    let both_mapped = is_mapped(&sandbox, &repo_a)
        && is_mapped(&sandbox, &repo_b)
        && is_mapped(&sandbox, &repo_during);
    j.guard(
        "all overlapping project adds and reinstall keep every mapping",
        res_a.is_ok() && res_b.is_ok() && res_r.is_ok() && both_mapped,
        json!({
            "aOk": res_a.is_ok(),
            "bOk": res_b.is_ok(),
            "reinstallOk": res_r.is_ok(),
            "allMapped": both_mapped,
        }),
    );

    j.step(
        "workstream start and restore wait out a slow agent reinstall past the background cap and keep every mapping",
    );
    cli.clear_logs();
    cli.set_file("reinstall_delay_ms.txt", Some("3200"));
    let (c_r, c_ws) = (server.client(), server.client());
    let reinstall_task = tokio::spawn(async move { c_r.update_agent_bundle().await });
    assert!(
        wait_until(SETTLE, || {
            cli.events().iter().any(|e| e == "reinstall:start")
        })
        .await,
        "reinstall started for workstream check"
    );
    let ws_during = c_ws
        .create_workstream(
            project_during.clone(),
            "During reinstall".into(),
            None,
            WorktreeMode::Isolated,
            None,
            None,
        )
        .await;
    let reinstall_ws = reinstall_task.await.expect("join reinstall for ws");
    cli.set_file("reinstall_delay_ms.txt", None);
    let wt_mapped = ws_during
        .as_ref()
        .is_ok_and(|view| is_mapped(&sandbox, Path::new(&view.item.worktree_path)));
    let proj_still_mapped = is_mapped(&sandbox, &repo_during);

    let (restore_ok, restore_mapped) = if let Ok(created) = &ws_during {
        let archived = client
            .archive_workstream(created.item.id.clone(), true)
            .await
            .is_ok();
        if archived {
            cli.clear_logs();
            cli.set_file("reinstall_delay_ms.txt", Some("3200"));
            let (c_r2, c_rest) = (server.client(), server.client());
            let reinstall2 = tokio::spawn(async move { c_r2.update_agent_bundle().await });
            assert!(
                wait_until(SETTLE, || {
                    cli.events().iter().any(|e| e == "reinstall:start")
                })
                .await,
                "reinstall started for restore check"
            );
            let restored = c_rest
                .restore_workstream(created.item.id.clone(), None)
                .await;
            let _ = reinstall2.await.expect("join reinstall for restore");
            cli.set_file("reinstall_delay_ms.txt", None);
            let mapped = restored
                .as_ref()
                .is_ok_and(|view| is_mapped(&sandbox, Path::new(&view.item.worktree_path)));
            (restored.is_ok(), mapped)
        } else {
            (false, false)
        }
    } else {
        (false, false)
    };
    j.guard(
        "isolated workstream start and restore wait out slow reinstall past the background cap and stay mapped",
        ws_during.is_ok()
            && reinstall_ws.is_ok()
            && wt_mapped
            && proj_still_mapped
            && restore_ok
            && restore_mapped,
        json!({
            "wsOk": ws_during.is_ok(),
            "reinstallOk": reinstall_ws.is_ok(),
            "worktreeMapped": wt_mapped,
            "projectStillMapped": proj_still_mapped,
            "restoreOk": restore_ok,
            "restoreMapped": restore_mapped,
        }),
    );

    j.step(
        "slow notes sync releases the config lock after its startup bound so a workstream and project add finish while sync keeps running",
    );
    cli.clear_logs();
    cli.set_flag("sync_hold.flag", true);
    cli.set_flag("sync_release.flag", false);
    while events_rx.try_recv().is_ok() {}
    let (c_sync, c_ws_sync, c_imp_sync) = (server.client(), server.client(), server.client());
    let sync_path = project_during.clone();
    let sync_task = tokio::spawn(async move { c_sync.sync_thoughts(sync_path, None).await });
    assert!(
        wait_until(SETTLE, || {
            cli.events().iter().any(|e| e == "thoughts_sync:start")
        })
        .await,
        "thoughts sync started"
    );
    let imp_during_sync = c_imp_sync
        .import_project(
            sandbox.as_given(&repo_during_sync).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await;
    let mut sync_wait_label = None;
    while let Ok(ev) = events_rx.try_recv() {
        if let RuntimeEvent::ProjectAddWaiting {
            activity: Some(label),
        } = ev
        {
            sync_wait_label = Some(label);
        }
    }
    let ws_during_sync = c_ws_sync
        .create_workstream(
            project_during.clone(),
            "During slow sync".into(),
            None,
            WorktreeMode::Isolated,
            None,
            None,
        )
        .await;
    let sync_still_running = !cli.events().iter().any(|e| e == "thoughts_sync:end");
    cli.set_flag("sync_release.flag", true);
    let sync_done = sync_task.await.expect("join slow sync");
    cli.set_flag("sync_hold.flag", false);
    cli.set_flag("sync_release.flag", false);
    let ws_sync_mapped = ws_during_sync
        .as_ref()
        .is_ok_and(|view| is_mapped(&sandbox, Path::new(&view.item.worktree_path)));
    let proj_sync_mapped = is_mapped(&sandbox, &repo_during_sync);
    j.guard(
        "project add shows plain sync wait wording, and workstream starts and maps while slow notes sync is still running",
        imp_during_sync.is_ok()
            && sync_wait_label.as_deref() == Some("Waiting for notes to sync\u{2026}")
            && ws_during_sync.is_ok()
            && sync_still_running
            && sync_done.is_ok()
            && ws_sync_mapped
            && proj_sync_mapped,
        json!({
            "importOk": imp_during_sync.is_ok(),
            "syncWaitLabel": sync_wait_label,
            "wsOk": ws_during_sync.is_ok(),
            "syncStillRunning": sync_still_running,
            "syncDoneOk": sync_done.is_ok(),
            "worktreeMapped": ws_sync_mapped,
            "projectMapped": proj_sync_mapped,
        }),
    );

    j.step(
        "workstream mapping still missing after retry falls back to a direct write under the lock",
    );
    cli.clear_logs();
    cli.set_flag("clobber_always.flag", true);
    let ws_fallback = client
        .create_workstream(
            project_during.clone(),
            "Direct mapping fallback".into(),
            None,
            WorktreeMode::Isolated,
            None,
            None,
        )
        .await;
    cli.set_flag("clobber_always.flag", false);
    let ws_fallback_runs = cli
        .log_lines()
        .iter()
        .filter(|line| line.starts_with("thoughts init "))
        .count();
    let ws_fallback_mapped = ws_fallback
        .as_ref()
        .is_ok_and(|view| is_mapped(&sandbox, Path::new(&view.item.worktree_path)));
    j.guard(
        "workstream creation retries thoughts init once then writes the mapping directly",
        ws_fallback.is_ok() && ws_fallback_runs == 2 && ws_fallback_mapped,
        json!({
            "wsOk": ws_fallback.is_ok(),
            "initRuns": ws_fallback_runs,
            "worktreeMapped": ws_fallback_mapped,
        }),
    );

    j.step("failed install unblocks, background work returns cli_busy, and cancelling a waiting project add leaves nothing behind");
    cli.clear_logs();
    cli.set_file("reinstall_delay_ms.txt", Some("350"));
    cli.set_flag("reinstall_fail.flag", true);
    let (c_fail, c_imp) = (server.client(), server.client());
    let fail_task = tokio::spawn(async move { c_fail.update_agent_bundle().await });
    assert!(
        wait_until(SETTLE, || {
            cli.events().iter().any(|e| e == "reinstall:start")
        })
        .await,
        "failing reinstall started"
    );
    let imp_after_fail = c_imp
        .import_project(
            sandbox.as_given(&repo_after_fail).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await;
    let fail_out = fail_task.await.expect("join failing reinstall");
    cli.set_flag("reinstall_fail.flag", false);

    let projects_dir = sandbox.root.join("created-projects");
    std::fs::create_dir_all(&projects_dir).expect("create projects dir");
    let make_req = |op: &str, name: &str| CreateProjectRequest {
        op_id: op.into(),
        name: name.into(),
        location: Some(sandbox.as_given(&projects_dir).display().to_string()),
        branch: Some("main".into()),
        scaffold: Scaffold {
            readme: true,
            gitignore: None,
        },
        github: None,
        thoughts_dir: None,
        profile: None,
        bootstrap_user: None,
    };

    cli.clear_logs();
    cli.set_file("reinstall_delay_ms.txt", Some("4500"));
    while events_rx.try_recv().is_ok() {}
    let (c_stall, c_bg, c_create, c_cancel) = (
        server.client(),
        server.client(),
        server.client(),
        server.client(),
    );
    let stall_task = tokio::spawn(async move { c_stall.update_agent_bundle().await });
    assert!(
        wait_until(SETTLE, || {
            cli.events().iter().any(|e| e == "reinstall:start")
        })
        .await,
        "stalled reinstall started"
    );
    let cancel_req = make_req("op-cancel", "cancelled-proj");
    let create_task = tokio::spawn(async move { c_create.create_project(cancel_req).await });
    let mut create_saw_wait_detail = false;
    let wait_deadline = Instant::now() + SETTLE;
    while Instant::now() < wait_deadline {
        if let Ok(Some(ev)) =
            tokio::time::timeout(Duration::from_millis(50), events_rx.recv()).await
            && let RuntimeEvent::ProjectCreateProgress {
                op_id,
                step: CreateStep::Thoughts,
                detail: Some(detail),
                ..
            } = ev
            && op_id == "op-cancel"
            && detail.contains("agent files")
        {
            create_saw_wait_detail = true;
            break;
        }
    }
    let cancelled_rpc = c_cancel
        .cancel_project_add()
        .await
        .expect("cancel_project_add");
    let cancelled_create = create_task.await.expect("join cancelled create");
    let cancel_code = cancelled_create.as_ref().err().map(|e| e.code.clone());
    let rolled_back = !projects_dir.join("cancelled-proj").exists()
        && !is_mapped(&sandbox, &projects_dir.join("cancelled-proj"));

    let bg_err = c_bg.sync_thoughts(project_during.clone(), None).await;
    let bg_code = bg_err.as_ref().err().map(|e| e.code.clone());
    let bg_msg = bg_err
        .as_ref()
        .err()
        .map(|e| e.message.clone())
        .unwrap_or_default();

    let _ = stall_task.await.expect("join stalled reinstall");
    cli.set_file("reinstall_delay_ms.txt", None);

    let retry_create = client
        .create_project(make_req("op-retry", "cancelled-proj"))
        .await;
    let retry_mapped = retry_create
        .as_ref()
        .is_ok_and(|res| is_mapped(&sandbox, Path::new(&res.project.path)));
    j.guard(
        "failed install unblocks, cancel during wait rolls back cleanly, background work gets cli_busy naming agent files, and retry succeeds",
        fail_out.is_err()
            && imp_after_fail.is_ok()
            && is_mapped(&sandbox, &repo_after_fail)
            && create_saw_wait_detail
            && cancelled_rpc
            && cancel_code.as_deref() == Some("project_add_cancelled")
            && rolled_back
            && bg_code.as_deref() == Some("cli_busy")
            && bg_msg.contains("agent files")
            && retry_create.is_ok()
            && retry_mapped,
        json!({
            "failedInstallErrored": fail_out.is_err(),
            "importAfterFailOk": imp_after_fail.is_ok(),
            "createSawWaitDetail": create_saw_wait_detail,
            "cancelledRpc": cancelled_rpc,
            "cancelCode": cancel_code,
            "rolledBack": rolled_back,
            "bgCode": bg_code,
            "bgNamesAgentFiles": bg_msg.contains("agent files"),
            "retryOk": retry_create.is_ok(),
            "retryMapped": retry_mapped,
        }),
    );

    j.step("external clobber recovers on bounded retry and fails cleanly without stranding if it repeats");
    cli.clear_logs();
    cli.set_flag("clobber_once.flag", true);
    let recovered = client
        .import_project(
            sandbox.as_given(&repo_ext_recover).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await;
    let recover_runs = cli
        .log_lines()
        .iter()
        .filter(|line| line.starts_with("thoughts init "))
        .count();
    let recover_mapped = is_mapped(&sandbox, &repo_ext_recover);

    cli.clear_logs();
    cli.set_flag("clobber_always.flag", true);
    let always_err = client
        .import_project(
            sandbox.as_given(&repo_ext_fail).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        )
        .await;
    cli.set_flag("clobber_always.flag", false);
    let always_runs = cli
        .log_lines()
        .iter()
        .filter(|line| line.starts_with("thoughts init "))
        .count();
    let always_code = always_err.as_ref().err().map(|e| e.code.clone());
    let boot = client.get_bootstrap().await.expect("bootstrap");
    let stranded = boot
        .projects
        .iter()
        .any(|p| p.path == sandbox.as_given(&repo_ext_fail).display().to_string());
    j.guard(
        "single external clobber recovers in 2 runs; repeated clobber stops at 2 runs without stranding",
        recovered.is_ok()
            && recover_runs == 2
            && recover_mapped
            && always_code.as_deref() == Some("project_mapping_lost")
            && always_runs == 2
            && !stranded,
        json!({
            "recoveredOk": recovered.is_ok(),
            "recoverRuns": recover_runs,
            "recoverMapped": recover_mapped,
            "alwaysCode": always_code,
            "alwaysRuns": always_runs,
            "stranded": stranded,
        }),
    );

    j.step("server restart while a finishing CLI command writes config still serializes the new server");
    cli.clear_logs();
    cli.set_flag("resolve_hold.flag", true);
    cli.set_flag("resolve_release.flag", false);
    let c_res = server.client();
    let _resolve_task = tokio::spawn(async move {
        let _ = c_res.resolve_agent_conflicts(vec![], vec![], true).await;
    });
    assert!(
        wait_until(SETTLE, || cli.events().iter().any(|e| e == "resolve:start")).await,
        "resolve started before shutdown"
    );
    client.request_shutdown().await.expect("request shutdown");
    sandbox.set_env("HYPRLAYER_CLI_SYNC_LOCK_SECS", "15");
    let server2 = Server::start(&sandbox).await;
    let overlapped_restart = !cli.events().iter().any(|e| e == "resolve:end");
    let client2 = server2.client();
    let _ = client2
        .announce_client(
            "e2e-cli-config-2".into(),
            "e2e-device".into(),
            TARGETED_EVENTS.iter().map(|k| k.to_string()).collect(),
        )
        .await;
    let mut events_rx2 = client2.take_events().expect("take server2 events");
    let c_imp2 = server2.client();
    let restart_path = sandbox.as_given(&repo_restart).display().to_string();
    let import_task = tokio::spawn(async move {
        c_imp2
            .import_project(restart_path, None, None, None, None, None)
            .await
    });
    let mut waited_across_restart = false;
    let deadline = Instant::now() + SETTLE;
    while Instant::now() < deadline {
        if let Ok(Some(ev)) =
            tokio::time::timeout(Duration::from_millis(50), events_rx2.recv()).await
            && let RuntimeEvent::ProjectAddWaiting { activity: Some(_) } = ev
        {
            waited_across_restart = true;
            break;
        }
    }
    cli.set_flag("resolve_release.flag", true);
    let import_restart = import_task.await.expect("join import across restart");
    let old_exited = wait_until(SETTLE, || cli.events().iter().any(|e| e == "resolve:end")).await;
    cli.set_flag("resolve_hold.flag", false);
    cli.set_flag("resolve_release.flag", false);
    let restart_mapped = is_mapped(&sandbox, &repo_restart);
    j.guard(
        "new server overlaps the old server's finishing CLI write, waits for it, and keeps its mapping",
        overlapped_restart
            && waited_across_restart
            && import_restart.is_ok()
            && old_exited
            && restart_mapped,
        json!({
            "overlappedRestart": overlapped_restart,
            "waitedAcrossRestart": waited_across_restart,
            "importOk": import_restart.is_ok(),
            "oldExited": old_exited,
            "restartMapped": restart_mapped,
        }),
    );

    j.step("archive right behind a syncing CLI releases early once child git starts, well before the 15 s cap");
    let ws_for_archive = client2
        .create_workstream(
            project_during.clone(),
            "Archive behind sync".into(),
            None,
            WorktreeMode::Isolated,
            None,
            None,
        )
        .await
        .expect("create workstream for archive check");
    cli.clear_logs();
    cli.set_flag("sync_git_child.flag", true);
    cli.set_flag("sync_release.flag", false);
    let c_sync2 = server2.client();
    let sync_path2 = project_during.clone();
    let sync_task2 = tokio::spawn(async move { c_sync2.sync_thoughts(sync_path2, None).await });
    assert!(
        wait_until(SETTLE, || {
            cli.events().iter().any(|e| e == "thoughts_sync:git_child")
        })
        .await,
        "thoughts sync spawned child git"
    );
    let archive_t0 = Instant::now();
    let archive_res = client2
        .archive_workstream(ws_for_archive.item.id.clone(), true)
        .await;
    let archive_fast = archive_t0.elapsed() < Duration::from_secs(5);
    let sync_still_running_after_archive = !cli.events().iter().any(|e| e == "thoughts_sync:end");
    cli.set_flag("sync_release.flag", true);
    let sync_done2 = sync_task2.await.expect("join git-child sync");
    cli.set_flag("sync_git_child.flag", false);
    cli.set_flag("sync_release.flag", false);
    j.guard(
        "archive finishes quickly while child git sync keeps running, well before the 15 s bound",
        archive_res.is_ok()
            && archive_fast
            && sync_still_running_after_archive
            && sync_done2.is_ok(),
        json!({
            "archiveOk": archive_res.is_ok(),
            "archiveFast": archive_fast,
            "syncStillRunning": sync_still_running_after_archive,
            "syncDoneOk": sync_done2.is_ok(),
        }),
    );

    let stopped = server2.shutdown(&client2).await;
    assert!(stopped.status.success(), "server2 stops cleanly");
    let _ = server;
    j.finish();
}

fn write_empty_git_thoughts_config(sandbox: &Sandbox) {
    let thoughts = sandbox.root.join("notes-repo-empty");
    std::fs::create_dir_all(&thoughts).expect("create empty notes repo dir");
    sandbox.git(&thoughts, &["init", "--quiet"]);
    sandbox.git(&thoughts, &["config", "user.name", "e2e"]);
    sandbox.git(&thoughts, &["config", "user.email", "e2e@example.test"]);

    let cfg_path = sandbox.cli_config();
    std::fs::create_dir_all(cfg_path.parent().expect("config parent")).expect("create config dir");
    let cfg = json!({
        "version": 4,
        "disableUpdateCheck": true,
        "autoUpdate": false,
        "thoughts": {
            "user": "e2e",
            "backend": {
                "kind": "git",
                "thoughtsRepo": thoughts.display().to_string(),
                "reposDir": "repos",
                "globalDir": "global"
            },
            "repoMappings": {},
            "profiles": {}
        }
    });
    std::fs::write(
        &cfg_path,
        serde_json::to_vec_pretty(&cfg).expect("encode cli config"),
    )
    .expect("write cli config");
}

async fn run_real_cli_config_serialization(scenario: &'static str, cli_version: &str) {
    let sandbox = Sandbox::with_cli_version(cli_version);
    write_empty_git_thoughts_config(&sandbox);

    let repo_a = sandbox.fixture_repo("real-during-a", &[("README.md", "# real-a\n")]);
    let repo_b = sandbox.fixture_repo("real-during-b", &[("README.md", "# real-b\n")]);
    let mut j = Journey::new(scenario, &sandbox);
    let server = Server::start(&sandbox).await;
    let client = server.client();
    let boot = client.get_bootstrap().await.expect("get_bootstrap");
    let detected = boot
        .binaries
        .iter()
        .find(|b| b.kind == hyprlayer_core::process::binaries::BinaryKind::Hyprlayer)
        .and_then(|b| b.version.as_deref());
    assert_eq!(
        detected,
        Some(cli_version),
        "sandbox should run real CLI {cli_version}"
    );

    j.step(&format!(
        "real CLI {cli_version} adds two projects concurrently on an empty notes folder alongside agent reinstall"
    ));
    let (c_reinstall, c_import_a, c_import_b) = (server.client(), server.client(), server.client());
    let (reinstall_res, import_a, import_b) = tokio::join!(
        c_reinstall.update_agent_bundle(),
        c_import_a.import_project(
            sandbox.as_given(&repo_a).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ),
        c_import_b.import_project(
            sandbox.as_given(&repo_b).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ),
    );
    let path_a = import_a
        .as_ref()
        .map(|p| p.path.clone())
        .unwrap_or_default();
    let path_b = import_b
        .as_ref()
        .map(|p| p.path.clone())
        .unwrap_or_default();
    let mapped_a = is_mapped(&sandbox, &repo_a);
    let mapped_b = is_mapped(&sandbox, &repo_b);
    let ws_a_ok = if import_a.is_ok() {
        client
            .create_workstream(
                path_a,
                "Real CLI workstream A".into(),
                None,
                WorktreeMode::Inplace,
                Some("main".into()),
                None,
            )
            .await
            .is_ok()
    } else {
        false
    };
    let ws_b_ok = if import_b.is_ok() {
        client
            .create_workstream(
                path_b,
                "Real CLI workstream B".into(),
                None,
                WorktreeMode::Inplace,
                Some("main".into()),
                None,
            )
            .await
            .is_ok()
    } else {
        false
    };
    j.guard(
        &format!(
            "two concurrent first project adds on an empty notes folder alongside real CLI {cli_version} ai reinstall both succeed, stay mapped, and start workstreams"
        ),
        reinstall_res.is_ok()
            && import_a.is_ok()
            && import_b.is_ok()
            && mapped_a
            && mapped_b
            && ws_a_ok
            && ws_b_ok,
        json!({
            "reinstallOk": reinstall_res.is_ok(),
            "importAOk": import_a.is_ok(),
            "importBOk": import_b.is_ok(),
            "mappedA": mapped_a,
            "mappedB": mapped_b,
            "workstreamAOk": ws_a_ok,
            "workstreamBOk": ws_b_ok,
        }),
    );

    let stopped = server.shutdown(&client).await;
    assert!(stopped.status.success(), "server stops cleanly");
    j.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_cli_166_config_serialization() {
    run_real_cli_config_serialization("real_cli_166_config_serialization", "1.6.6").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_cli_167_config_serialization() {
    run_real_cli_config_serialization("real_cli_167_config_serialization", "1.6.7").await;
}
