use std::path::PathBuf;
use std::time::{Duration, Instant};

use hyprlayer_core::WorktreeMode;
use hyprlayer_core::process::binaries::BinaryKind;
use hyprlayer_core::repos::Scaffold;
use hyprlayer_core::runtime::cli_auto_update::{
    CliAutoUpdateOutcome, CliAutoUpdateSkip, CliInstallOrigin,
};
use hyprlayer_core::runtime::projects::CreateProjectRequest;
use hyprlayer_desktop::config::{Config, Launch};
use hyprlayer_desktop::io::Io;
use hyprlayer_e2e::desktop::{Shell, release};
use hyprlayer_e2e::flows::onboard_and_import;
use hyprlayer_e2e::{Journey, Sandbox, Server, Value, json};

const SETTLE: Duration = Duration::from_secs(30);
const RECORD_FILE: &str = "cli-auto-update.json";
const MARKER_FILE: &str = "hyprlayer.install-method";

struct FakePm {
    state_dir: PathBuf,
    bin_dir: PathBuf,
    hyprlayer_bin: PathBuf,
}

impl FakePm {
    fn install(sandbox: &mut Sandbox) -> Self {
        let state_dir = sandbox.root.join("fake-pm");
        std::fs::create_dir_all(&state_dir).expect("create fake-pm dir");
        let bin_dir = sandbox.root.join("bin");
        let source = PathBuf::from(env!("CARGO_BIN_EXE_fake_cli_pm"));
        let ext = std::env::consts::EXE_SUFFIX;

        let stage = |name: &str| -> PathBuf {
            let dest = bin_dir.join(format!("{name}{ext}"));
            let _ = std::fs::remove_file(&dest);
            hyprlayer_core::process::copy_executable(&source, &dest).expect("copy fake_cli_pm");
            dest
        };
        let hyprlayer_bin = stage("hyprlayer");
        for pm in ["brew", "winget", "paru", "yay", "scoop", "cargo"] {
            let _ = stage(pm);
        }

        let settings_path = sandbox.app_config.join("settings.json");
        let mut settings: Value = serde_json::from_str(
            &std::fs::read_to_string(&settings_path).expect("read settings.json"),
        )
        .expect("parse settings.json");
        if let Some(overrides) = settings
            .get_mut("binaryOverrides")
            .and_then(Value::as_object_mut)
        {
            overrides.remove("hyprlayer");
        }
        std::fs::write(
            &settings_path,
            serde_json::to_vec_pretty(&settings).expect("encode settings.json"),
        )
        .expect("write settings.json");

        set_disable_update_check(sandbox, false);
        sandbox.set_env("FAKE_CLI_PM_DIR", state_dir.as_os_str());
        sandbox.set_env("FAKE_CLI_CONFIG", sandbox.cli_config().as_os_str());
        sandbox.set_env("HYPRLAYER_CLI_AUTO_UPDATE_TIMEOUT_SECS", "8");
        sandbox.set_env("HYPRLAYER_CLI_REGISTER_WAIT_SECS", "2");

        let pm = Self {
            state_dir,
            bin_dir,
            hyprlayer_bin,
        };
        pm.set_current("1.6.4");
        pm.set_available("1.6.5");
        pm.set_marker(Some("homebrew"));
        pm
    }

    fn set_current(&self, version: &str) {
        std::fs::write(
            self.state_dir.join("current_version.txt"),
            format!("{version}\n"),
        )
        .expect("write current version");
    }

    fn set_available(&self, version: &str) {
        std::fs::write(
            self.state_dir.join("available_version.txt"),
            format!("{version}\n"),
        )
        .expect("write available version");
    }

    fn set_marker(&self, value: Option<&str>) {
        let path = self.bin_dir.join(MARKER_FILE);
        match value {
            Some(v) => std::fs::write(&path, format!("{v}\n")).expect("write marker"),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn set_flag(&self, name: &str, on: bool) {
        let path = self.state_dir.join(name);
        if on {
            std::fs::write(&path, "1\n").expect("write flag");
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }

    fn set_file(&self, name: &str, value: Option<&str>) {
        let path = self.state_dir.join(name);
        match value {
            Some(v) => std::fs::write(&path, v).expect("write file"),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    fn log_lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.state_dir.join("log.txt"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn clear_log(&self) {
        let _ = std::fs::remove_file(self.state_dir.join("log.txt"));
        let _ = std::fs::remove_file(self.state_dir.join("events.log"));
        let _ = std::fs::remove_file(self.state_dir.join("grandchild.pid"));
    }

    fn events(&self) -> Vec<String> {
        std::fs::read_to_string(self.state_dir.join("events.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn current(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("current_version.txt"))
            .unwrap_or_default()
            .trim()
            .to_string()
    }
}

fn set_disable_update_check(sandbox: &Sandbox, disabled: bool) {
    let path = sandbox.cli_config();
    let mut cfg: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read cli config"))
            .expect("parse cli config");
    cfg["disableUpdateCheck"] = json!(disabled);
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&cfg).expect("encode cli config"),
    )
    .expect("write cli config");
}

fn backdate_below_floor_check(sandbox: &Sandbox) {
    let path = sandbox.app_data.join(RECORD_FILE);
    let mut val: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read cli-auto-update.json"))
            .expect("parse cli-auto-update.json");
    val["belowFloorCheckedAt"] = json!(1);
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&val).expect("encode record"),
    )
    .expect("write backdated record");
}

fn repo_is_mapped(sandbox: &Sandbox, project_path: &str) -> bool {
    let canonical = dunce::canonicalize(project_path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| project_path.to_string());
    std::fs::read_to_string(sandbox.cli_config())
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|val| {
            let mappings = val.get("thoughts")?.get("repoMappings")?;
            mappings
                .get(project_path)
                .or_else(|| mappings.get(&canonical))
                .map(|_| true)
        })
        .unwrap_or(false)
}

fn recorded_app_version(sandbox: &Sandbox) -> Option<String> {
    let raw = std::fs::read_to_string(sandbox.app_data.join(RECORD_FILE)).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("lastCheckedAppVersion")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    pred()
}

fn app_config(version: &str, enabled: bool) -> impl FnOnce(Config) -> Config {
    let rel = release(version, "Release", &["Notes"]);
    move |c| Config {
        release: rel,
        cli_auto_update: enabled,
        ..c
    }
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: kill with signal 0 only checks whether pid exists.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: OpenProcess and GetExitCodeProcess are valid Win32 calls on a pid.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
            CloseHandle(handle);
            ok
        }
    }
}

fn cli_version_from_bootstrap(
    bootstrap: &hyprlayer_core::runtime::projects::BootstrapResult,
) -> Option<String> {
    bootstrap
        .binaries
        .iter()
        .find(|b| b.kind == BinaryKind::Hyprlayer)
        .and_then(|b| b.version.clone())
}

#[test]
fn gpui_cli_auto_update() {
    let io = Io::start();
    let mut sandbox = Sandbox::new();
    sandbox.stage_tool("claude", hyprlayer_e2e::claude_stubs::PRESENT);
    let pm = FakePm::install(&mut sandbox);
    let mut j = Journey::new("gpui_cli_auto_update", &sandbox);
    let server = io.handle().block_on(Server::start(&sandbox));
    let client = server.client();

    j.step("dev builds and isolated packaged launches do not trigger automatic CLI updates");
    let plain = Launch::default();
    let with_profile = Launch::parse(["--profile-dir".into(), "/tmp/p".into()]).expect("parse");
    let with_attach = Launch::parse(["--attach".into(), "/tmp/s".into()]).expect("parse");
    let launch_policy_ok = plain.cli_auto_update_enabled(true, None)
        && !plain.cli_auto_update_enabled(false, None)
        && !plain.cli_auto_update_enabled(false, Some("0"))
        && plain.cli_auto_update_enabled(false, Some("1"))
        && !with_profile.cli_auto_update_enabled(true, None)
        && with_profile.cli_auto_update_enabled(true, Some("1"))
        && !with_attach.cli_auto_update_enabled(true, None)
        && with_attach.cli_auto_update_enabled(true, Some("1"));
    let mut shell = Shell::open_as(&io, &sandbox, "app", app_config("0.11.0", false));
    let (up, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    std::thread::sleep(Duration::from_millis(250));
    j.guard(
        "dev build and isolated launches stay off unless HYPRLAYER_AUTO_UPDATE_CLI=1",
        launch_policy_ok
            && up
            && pm.log_lines().is_empty()
            && recorded_app_version(&sandbox).is_none(),
        json!({
            "launchPolicyOk": launch_policy_ok,
            "log": pm.log_lines(),
            "recorded": recorded_app_version(&sandbox),
        }),
    );

    j.step("older server without cli_auto_update connects without running an update");
    shell.link().hide_features(&["cli_auto_update"]);
    let mut shell = shell.reopen_as(&io, &sandbox, "app", app_config("0.11.0", true));
    let (up, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    std::thread::sleep(Duration::from_millis(250));
    j.guard(
        "server without feature stays connected and runs nothing",
        up && pm.log_lines().is_empty() && recorded_app_version(&sandbox).is_none(),
        json!({ "log": pm.log_lines(), "recorded": recorded_app_version(&sandbox) }),
    );
    shell.link().hide_features(&[]);

    j.step("1.6.6 up to date is treated as below the 1.6.7 floor and backed off for a day");
    pm.set_flag("tap_stale.flag", true);
    pm.set_current("1.6.6");
    pm.set_available("1.6.6");
    let mut shell = shell.reopen_as(&io, &sandbox, "app", app_config("0.11.0", true));
    let (checked, _) = shell.wait(SETTLE, |_| {
        pm.log_lines()
            .iter()
            .any(|l| l == "hyprlayer self-update --check")
    });
    std::thread::sleep(Duration::from_millis(200));
    let log = pm.log_lines();
    pm.clear_log();
    let backoff = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.11.0".into()))
        .expect("backoff rpc");
    let backoff_log = pm.log_lines();
    j.guard(
        "1.6.6 up to date does not record version, backs off within 24h, and leaves 1.6.7 retryable next day",
        checked
            && log.iter().any(|l| l == "brew update")
            && !log.iter().any(|l| l.starts_with("brew upgrade"))
            && pm.current() == "1.6.6"
            && recorded_app_version(&sandbox).is_none()
            && backoff
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::BelowFloorBackoff,
                }
            && backoff_log.is_empty(),
        json!({
            "log": log,
            "current": pm.current(),
            "recorded": recorded_app_version(&sandbox),
            "backoff": backoff,
            "backoffLog": backoff_log,
        }),
    );

    j.step("a day later 1.6.7 is on offer, and a failed upgrade does not record the version");
    backdate_below_floor_check(&sandbox);
    pm.clear_log();
    pm.set_available("1.6.7");
    pm.set_flag("tap_stale.flag", true);
    pm.set_flag("upgrade_fail.flag", true);
    let mut shell = shell.reopen_as(&io, &sandbox, "app", app_config("0.11.0", true));
    let (tried, _) = shell.wait(SETTLE, |_| {
        pm.log_lines().iter().any(|l| l == "brew upgrade hyprlayer")
    });
    std::thread::sleep(Duration::from_millis(200));
    j.guard(
        "failed attempt runs once, keeps 1.6.6, and leaves version unrecorded",
        tried && pm.current() == "1.6.6" && recorded_app_version(&sandbox).is_none(),
        json!({ "log": pm.log_lines(), "current": pm.current(), "recorded": recorded_app_version(&sandbox) }),
    );

    j.step(
        "next launch retries, refreshes stale tap, upgrades to 1.6.7, and emits BinariesChanged",
    );
    pm.clear_log();
    pm.set_flag("upgrade_fail.flag", false);
    pm.set_flag("tap_stale.flag", true);
    let mut shell = shell.reopen_as(&io, &sandbox, "app", app_config("0.11.0", true));
    let (upgraded, _) = shell.wait(SETTLE, |_| {
        recorded_app_version(&sandbox).as_deref() == Some("0.11.0")
    });
    let boot = io
        .handle()
        .block_on(client.get_bootstrap())
        .expect("get_bootstrap");
    let detected = cli_version_from_bootstrap(&boot);
    j.guard(
        "upgrades once to 1.6.7, updates detected binary version, and records 0.11.0",
        upgraded
            && pm.current() == "1.6.7"
            && detected.as_deref() == Some("1.6.7")
            && pm.log_lines()
                == vec![
                    "brew update",
                    "hyprlayer self-update --check",
                    "brew fetch hyprlayer",
                    "brew upgrade hyprlayer",
                ],
        json!({ "log": pm.log_lines(), "current": pm.current(), "detected": detected, "recorded": recorded_app_version(&sandbox) }),
    );

    j.step("relaunching the same app version does not run again");
    pm.clear_log();
    let mut shell = shell.reopen_as(&io, &sandbox, "app", app_config("0.11.0", true));
    let (up, _) = shell.wait(SETTLE, |d| d["connection"]["state"] == json!("connected"));
    std::thread::sleep(Duration::from_millis(250));
    j.guard(
        "same app version runs zero package-manager commands",
        up && pm.log_lines().is_empty(),
        json!({ "log": pm.log_lines() }),
    );

    j.step("next app version when CLI is already up to date checks once and skips upgrade");
    pm.clear_log();
    let mut shell = shell.reopen_as(&io, &sandbox, "app", app_config("0.12.0", true));
    let (settled, _) = shell.wait(SETTLE, |_| {
        recorded_app_version(&sandbox).as_deref() == Some("0.12.0")
    });
    j.guard(
        "checks fresh tap, sees 1.6.7 up to date, skips upgrade, and records 0.12.0",
        settled
            && pm.log_lines() == vec!["brew update", "hyprlayer self-update --check"]
            && pm.current() == "1.6.7",
        json!({ "log": pm.log_lines(), "recorded": recorded_app_version(&sandbox) }),
    );
    drop(shell);

    j.step("respects disableUpdateCheck and leaves AUR, Unknown, Scoop, Cargo, WindowsInstaller and user overrides alone");
    pm.set_available("1.6.8");
    pm.clear_log();
    set_disable_update_check(&sandbox, true);
    let disabled = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.13.0".into()))
        .expect("disabled rpc");
    set_disable_update_check(&sandbox, false);

    pm.set_marker(Some("aur"));
    let aur = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.14.0".into()))
        .expect("aur rpc");

    pm.set_marker(None);
    let unknown = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.15.0".into()))
        .expect("unknown rpc");

    pm.set_marker(Some("scoop"));
    let scoop = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.16.0".into()))
        .expect("scoop rpc");

    pm.set_marker(Some("cargo"));
    let cargo = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.17.0".into()))
        .expect("cargo rpc");

    pm.set_marker(Some("windows-installer"));
    let win_installer = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.17.5".into()))
        .expect("windows-installer rpc");

    pm.set_marker(Some("homebrew"));
    io.handle()
        .block_on(client.set_binary_override(
            BinaryKind::Hyprlayer,
            Some(pm.hyprlayer_bin.display().to_string()),
        ))
        .expect("set override");
    let overridden = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.18.0".into()))
        .expect("override rpc");
    io.handle()
        .block_on(client.set_binary_override(BinaryKind::Hyprlayer, None))
        .expect("clear override");

    j.guard(
        "every ineligible origin, disableUpdateCheck, and override is skipped with zero commands",
        disabled
            == CliAutoUpdateOutcome::Skipped {
                skip: CliAutoUpdateSkip::DisabledInConfig,
            }
            && aur
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::UnsupportedOrigin {
                        origin: CliInstallOrigin::Aur,
                    },
                }
            && unknown
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::UnsupportedOrigin {
                        origin: CliInstallOrigin::Unknown,
                    },
                }
            && scoop
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::UnsupportedOrigin {
                        origin: CliInstallOrigin::Scoop,
                    },
                }
            && cargo
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::UnsupportedOrigin {
                        origin: CliInstallOrigin::Cargo,
                    },
                }
            && win_installer
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::UnsupportedOrigin {
                        origin: CliInstallOrigin::WindowsInstaller,
                    },
                }
            && overridden
                == CliAutoUpdateOutcome::Skipped {
                    skip: CliAutoUpdateSkip::UserOverride,
                }
            && pm.log_lines().is_empty()
            && pm.current() == "1.6.7",
        json!({
            "disabled": disabled,
            "aur": aur,
            "unknown": unknown,
            "scoop": scoop,
            "cargo": cargo,
            "windowsInstaller": win_installer,
            "overridden": overridden,
            "log": pm.log_lines(),
        }),
    );

    j.step("winget runs with unattended flags pinned to the checked version");
    pm.clear_log();
    pm.set_marker(Some("winget"));
    pm.set_current("1.6.6");
    pm.set_available("1.6.7");
    io.handle()
        .block_on(client.redetect_binaries())
        .expect("redetect");
    let winget_out = io
        .handle()
        .block_on(client.auto_update_hyprlayer_cli("0.19.0".into()))
        .expect("winget rpc");

    j.guard(
        "winget updates unattended with --version pinned",
        winget_out
            == CliAutoUpdateOutcome::Updated {
                from: Some("1.6.6".into()),
                to: "1.6.7".into(),
                origin: CliInstallOrigin::Winget,
            }
            && pm.current() == "1.6.7",
        json!({ "winget": winget_out, "log": pm.log_lines() }),
    );

    j.step("a newer desktop joining an in-flight check records its own version after");
    pm.clear_log();
    pm.set_marker(Some("homebrew"));
    pm.set_available("1.6.8");
    pm.set_file("upgrade_delay_ms.txt", Some("800"));
    let (older_out, newer_out, recorded_after_join) = io.handle().block_on(async {
        let c1 = server.client();
        let c2 = server.client();
        let older =
            tokio::spawn(async move { c1.auto_update_hyprlayer_cli("0.19.5".into()).await });
        assert!(
            wait_until(SETTLE, || pm.events().iter().any(|e| e == "upgrade:start")),
            "older upgrade started"
        );
        let newer =
            tokio::spawn(async move { c2.auto_update_hyprlayer_cli("0.20.0".into()).await });
        let r1 = older.await.expect("join older").expect("older rpc");
        let r2 = newer.await.expect("join newer").expect("newer rpc");
        (r1, r2, recorded_app_version(&sandbox))
    });
    pm.set_file("upgrade_delay_ms.txt", None);
    j.guard(
        "newer desktop checks after the older run finishes and records 0.20.0",
        older_out
            == CliAutoUpdateOutcome::Updated {
                from: Some("1.6.7".into()),
                to: "1.6.8".into(),
                origin: CliInstallOrigin::Homebrew,
            }
            && newer_out
                == CliAutoUpdateOutcome::UpToDate {
                    version: "1.6.8".into(),
                }
            && recorded_after_join.as_deref() == Some("0.20.0"),
        json!({
            "older": older_out,
            "newer": newer_out,
            "recorded": recorded_after_join,
        }),
    );

    j.step("busy CLI at launch retries non-queuing in the same run once free");
    pm.clear_log();
    pm.set_marker(Some("homebrew"));
    pm.set_available("1.6.9");
    pm.set_file("ai_status_delay_ms.txt", Some("1200"));
    let (retry_out, second_ai_fast, recorded_after_retry) = io.handle().block_on(async {
        let c1 = server.client();
        let c2 = server.client();
        let c3 = server.client();
        let first_ai = tokio::spawn(async move { c1.get_ai_status().await });
        assert!(
            wait_until(SETTLE, || pm
                .events()
                .iter()
                .any(|e| e == "ai_status:start")),
            "first ai status started"
        );
        let auto_task =
            tokio::spawn(async move { c2.auto_update_hyprlayer_cli("0.21.0".into()).await });
        assert!(
            wait_until(SETTLE, || pm
                .log_lines()
                .iter()
                .any(|l| l == "brew fetch hyprlayer")),
            "auto-update reached lock retry after brew fetch"
        );
        pm.set_file("ai_status_delay_ms.txt", None);
        let t0 = Instant::now();
        let second = c3.get_ai_status().await;
        let fast = second.is_ok() && t0.elapsed() < Duration::from_millis(800);
        assert!(first_ai.await.expect("join first ai").is_ok());
        let out = auto_task.await.expect("join auto").expect("auto rpc");
        (out, fast, recorded_app_version(&sandbox))
    });
    j.guard(
        "auto-update waits non-queuing for the busy CLI to free up and completes in the same run",
        retry_out
            == CliAutoUpdateOutcome::Updated {
                from: Some("1.6.8".into()),
                to: "1.6.9".into(),
                origin: CliInstallOrigin::Homebrew,
            }
            && second_ai_fast
            && recorded_after_retry.as_deref() == Some("0.21.0")
            && pm.current() == "1.6.9",
        json!({
            "outcome": retry_out,
            "secondAiFast": second_ai_fast,
            "recorded": recorded_after_retry,
        }),
    );

    j.step("during a slow upgrade, creating a workstream succeeds and removing a project fails cleanly without losing notes cleanup");
    let repo = sandbox.fixture_repo("demo", &[("README.md", "# demo\n")]);
    let repo2 = sandbox.fixture_repo("demo2", &[("README.md", "# demo2\n")]);
    let project = io
        .handle()
        .block_on(onboard_and_import(&mut j, &client, &sandbox, &repo));
    let project2 = io
        .handle()
        .block_on(client.import_project(
            sandbox.as_given(&repo2).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ))
        .expect("import demo2")
        .path;
    pm.clear_log();
    pm.set_marker(Some("homebrew"));
    pm.set_available("1.6.10");
    pm.set_file("upgrade_delay_ms.txt", Some("4000"));
    let (ws_ok, ws_before_end, rm_during_code, kept_during, upgrade_out, rm_after_ok, gone_after) =
        io.handle().block_on(async {
            let c_up = server.client();
            let c_ws = server.client();
            let c_rm = server.client();
            let up_task =
                tokio::spawn(async move { c_up.auto_update_hyprlayer_cli("0.21.5".into()).await });
            assert!(
                wait_until(SETTLE, || pm.events().iter().any(|e| e == "upgrade:start")),
                "slow upgrade started"
            );
            let (ws, rm_during) = tokio::join!(
                c_ws.create_workstream(
                    project,
                    "During CLI upgrade".into(),
                    None,
                    WorktreeMode::Isolated,
                    None,
                    None,
                ),
                c_rm.remove_project(project2.clone(), false),
            );
            let finished_before_upgrade = !pm.events().iter().any(|e| e == "upgrade:end");
            let rm_code = rm_during.err().map(|e| e.code);
            let boot_during = client.get_bootstrap().await.expect("bootstrap during");
            let still_in_db = boot_during.projects.iter().any(|p| p.path == project2);
            let still_mapped = repo_is_mapped(&sandbox, &project2);
            let still_linked = repo2.join("thoughts").exists();
            let up = up_task
                .await
                .expect("join slow upgrade")
                .expect("slow upgrade rpc");
            let rm_after = client.remove_project(project2.clone(), false).await;
            let boot_after = client.get_bootstrap().await.expect("bootstrap after");
            let gone_db = !boot_after.projects.iter().any(|p| p.path == project2);
            let gone_mapped = !repo_is_mapped(&sandbox, &project2);
            let gone_links = !repo2.join("thoughts").exists();
            (
                ws.is_ok(),
                finished_before_upgrade,
                rm_code,
                still_in_db && still_mapped && still_linked,
                up,
                rm_after.is_ok(),
                gone_db && gone_mapped && gone_links,
            )
        });
    pm.set_file("upgrade_delay_ms.txt", None);
    j.guard(
        "workstream creation finishes during upgrade, removal is refused cleanly with nothing changed, and second removal cleans all of it",
        ws_ok
            && ws_before_end
            && rm_during_code.as_deref() == Some("cli_updating")
            && kept_during
            && upgrade_out
                == CliAutoUpdateOutcome::Updated {
                    from: Some("1.6.9".into()),
                    to: "1.6.10".into(),
                    origin: CliInstallOrigin::Homebrew,
                }
            && rm_after_ok
            && gone_after,
        json!({
            "workstreamCreated": ws_ok,
            "finishedBeforeUpgradeEnd": ws_before_end,
            "removeDuringCode": rm_during_code,
            "keptDuring": kept_during,
            "upgrade": upgrade_out,
            "removeAfterOk": rm_after_ok,
            "goneAfter": gone_after,
        }),
    );

    j.step("startup self-update retries a skipped CLI command once and errors if it repeats");
    let repo3 = sandbox.fixture_repo("demo3", &[("README.md", "# demo3\n")]);
    let repo4 = sandbox.fixture_repo("demo4", &[("README.md", "# demo4\n")]);
    pm.clear_log();
    pm.set_file("startup_self_update.txt", Some("once:1.6.11"));
    let project3 = io
        .handle()
        .block_on(client.import_project(
            sandbox.as_given(&repo3).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ))
        .expect("import demo3 after startup self-update retry")
        .path;
    let once_runs = pm
        .log_lines()
        .iter()
        .filter(|l| l.starts_with("hyprlayer thoughts init "))
        .count();
    let once_mapped = repo_is_mapped(&sandbox, &project3) && repo3.join("thoughts").exists();
    let refreshed_version = cli_version_from_bootstrap(
        &io.handle()
            .block_on(client.get_bootstrap())
            .expect("bootstrap after startup self-update"),
    );

    pm.clear_log();
    pm.set_file("startup_self_update.txt", Some("always:1.6.12"));
    let repeat_import_err = io
        .handle()
        .block_on(client.import_project(
            sandbox.as_given(&repo4).display().to_string(),
            None,
            None,
            None,
            None,
            None,
        ))
        .is_err();
    let repeat_import_runs = pm
        .log_lines()
        .iter()
        .filter(|l| l.starts_with("hyprlayer thoughts init "))
        .count();
    let repeat_not_mapped =
        !repo_is_mapped(&sandbox, &sandbox.as_given(&repo4).display().to_string())
            && !repo4.join("thoughts").exists();

    pm.clear_log();
    let repeat_check_err = io
        .handle()
        .block_on(client.hyprlayer_cli_update_check())
        .is_err();
    let repeat_check_runs = pm
        .log_lines()
        .iter()
        .filter(|l| l.as_str() == "hyprlayer self-update --check")
        .count();
    pm.set_file("startup_self_update.txt", None);
    j.guard(
        "retries once leaving repo mapping and refreshed CLI version, and errors after two runs when it repeats",
        once_runs == 2
            && once_mapped
            && refreshed_version.as_deref() == Some("1.6.11")
            && repeat_import_err
            && repeat_import_runs == 2
            && repeat_not_mapped
            && repeat_check_err
            && repeat_check_runs == 2,
        json!({
            "onceRuns": once_runs,
            "onceMapped": once_mapped,
            "refreshedVersion": refreshed_version,
            "repeatImportErr": repeat_import_err,
            "repeatImportRuns": repeat_import_runs,
            "repeatNotMapped": repeat_not_mapped,
            "repeatCheckErr": repeat_check_err,
            "repeatCheckRuns": repeat_check_runs,
        }),
    );

    j.step("clone and create wait through a short update, and roll back cleanly when an update exceeds the wait");
    let projects_dir = sandbox.root.join("cli-update-projects");
    std::fs::create_dir_all(&projects_dir).expect("create projects dir");
    let location = sandbox.as_given(&projects_dir).display().to_string();
    let source_url = sandbox.as_given(&repo).display().to_string();
    let make_create_req = |op: &str, name: &str| CreateProjectRequest {
        op_id: op.into(),
        name: name.into(),
        location: Some(location.clone()),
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

    pm.clear_log();
    pm.set_marker(Some("homebrew"));
    pm.set_available("1.6.13");
    pm.set_file("upgrade_delay_ms.txt", Some("1200"));
    let (short_clone_ok, short_create_ok, short_mapped) = io.handle().block_on(async {
        let c_up = server.client();
        let c_cl = server.client();
        let c_cr = server.client();
        let up_task =
            tokio::spawn(async move { c_up.auto_update_hyprlayer_cli("0.21.6".into()).await });
        assert!(
            wait_until(SETTLE, || pm.events().iter().any(|e| e == "upgrade:start")),
            "short upgrade started"
        );
        let (cloned, created) = tokio::join!(
            c_cl.clone_project(
                source_url.clone(),
                Some(location.clone()),
                Some("cloned-short".into()),
                None,
                None,
                None,
            ),
            c_cr.create_project(make_create_req("op-short", "created-short")),
        );
        let _ = up_task
            .await
            .expect("join short upgrade")
            .expect("short rpc");
        let mapped = cloned
            .as_ref()
            .is_ok_and(|p| repo_is_mapped(&sandbox, &p.path))
            && created
                .as_ref()
                .is_ok_and(|p| repo_is_mapped(&sandbox, &p.project.path));
        (cloned.is_ok(), created.is_ok(), mapped)
    });

    pm.clear_log();
    pm.set_available("1.6.14");
    pm.set_file("upgrade_delay_ms.txt", Some("4500"));
    let (
        long_clone_code,
        long_create_code,
        long_rolled_back,
        retry_clone_ok,
        retry_create_ok,
        retry_mapped,
    ) = io.handle().block_on(async {
        let c_up = server.client();
        let c_cl = server.client();
        let c_cr = server.client();
        let up_task =
            tokio::spawn(async move { c_up.auto_update_hyprlayer_cli("0.21.7".into()).await });
        assert!(
            wait_until(SETTLE, || pm.events().iter().any(|e| e == "upgrade:start")),
            "long upgrade started"
        );
        let (cloned, created) = tokio::join!(
            c_cl.clone_project(
                source_url.clone(),
                Some(location.clone()),
                Some("cloned-long".into()),
                None,
                None,
                None,
            ),
            c_cr.create_project(make_create_req("op-long", "created-long")),
        );
        let clone_code = cloned.err().map(|e| e.code);
        let create_code = created.err().map(|e| e.code);
        let rolled_back = !projects_dir.join("cloned-long").exists()
            && !projects_dir.join("created-long").exists();
        let _ = up_task.await.expect("join long upgrade").expect("long rpc");

        let retry_clone = client
            .clone_project(
                source_url.clone(),
                Some(location.clone()),
                Some("cloned-long".into()),
                None,
                None,
                None,
            )
            .await;
        let retry_create = client
            .create_project(make_create_req("op-long-retry", "created-long"))
            .await;
        let mapped = retry_clone
            .as_ref()
            .is_ok_and(|p| repo_is_mapped(&sandbox, &p.path))
            && retry_create
                .as_ref()
                .is_ok_and(|p| repo_is_mapped(&sandbox, &p.project.path));
        (
            clone_code,
            create_code,
            rolled_back,
            retry_clone.is_ok(),
            retry_create.is_ok(),
            mapped,
        )
    });
    pm.set_file("upgrade_delay_ms.txt", None);
    j.guard(
        "short update lets clone and create succeed; longer update refuses both with rollback so retries succeed",
        short_clone_ok
            && short_create_ok
            && short_mapped
            && long_clone_code.as_deref() == Some("cli_updating")
            && long_create_code.as_deref() == Some("cli_updating")
            && long_rolled_back
            && retry_clone_ok
            && retry_create_ok
            && retry_mapped,
        json!({
            "shortCloneOk": short_clone_ok,
            "shortCreateOk": short_create_ok,
            "shortMapped": short_mapped,
            "longCloneCode": long_clone_code,
            "longCreateCode": long_create_code,
            "longRolledBack": long_rolled_back,
            "retryCloneOk": retry_clone_ok,
            "retryCreateOk": retry_create_ok,
            "retryMapped": retry_mapped,
        }),
    );

    j.step("hanging or prompting package manager does not block other RPCs and its process tree is killed");
    pm.clear_log();
    pm.set_available("1.6.15");
    pm.set_file("hang_mode.txt", Some("upgrade"));
    let (hang_out, rpc_unblocked, stdin_eof, grandchild_dead) = io.handle().block_on(async {
        let c_hang = server.client();
        let c_fast = server.client();
        let hang_task =
            tokio::spawn(async move { c_hang.auto_update_hyprlayer_cli("0.22.0".into()).await });
        let pid_path = pm.state_dir.join("grandchild.pid");
        let spawned = wait_until(SETTLE, || {
            std::fs::read_to_string(&pid_path)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some()
        });
        let grandchild_pid: Option<u32> = std::fs::read_to_string(&pid_path)
            .ok()
            .and_then(|s| s.trim().parse().ok());

        let t0 = Instant::now();
        let boot = c_fast.get_bootstrap().await;
        let ws = c_fast.list_all_workstreams().await;
        let unblocked = boot.is_ok() && ws.is_ok() && t0.elapsed() < Duration::from_secs(1);

        let out = hang_task.await.expect("join hang").expect("hang rpc");
        let dead = wait_until(Duration::from_secs(5), || {
            grandchild_pid.is_some_and(|pid| !process_alive(pid))
        });
        let eof = pm
            .log_lines()
            .iter()
            .any(|l| l.contains("hang phase=upgrade stdin_eof=true"));
        (out, spawned && unblocked, eof, dead)
    });
    pm.set_file("hang_mode.txt", None);
    let hang_failed = matches!(hang_out, CliAutoUpdateOutcome::Failed { .. });
    j.guard(
        "other RPCs stay unblocked, stdin is closed, timeout kills the process tree, and version stays unrecorded",
        rpc_unblocked
            && stdin_eof
            && grandchild_dead
            && hang_failed
            && recorded_app_version(&sandbox).as_deref() == Some("0.21.7"),
        json!({
            "unblocked": rpc_unblocked,
            "stdinEof": stdin_eof,
            "grandchildDead": grandchild_dead,
            "failed": hang_failed,
            "recorded": recorded_app_version(&sandbox),
        }),
    );

    let stopped = io.handle().block_on(server.shutdown(&client));
    assert!(stopped.status.success(), "server stops cleanly");
    j.finish();
}
