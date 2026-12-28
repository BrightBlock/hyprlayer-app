use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

fn append_line(path: &Path, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn role_from_exe() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
        .unwrap_or_else(|| "unknown".into())
}

fn maybe_hang(state_dir: &Path, role: &str, phase: &str) {
    if read_trimmed(&state_dir.join("hang_mode.txt")).as_deref() != Some(phase) {
        return;
    }
    let mut buf = [0u8; 16];
    let stdin_eof = std::io::stdin()
        .read(&mut buf)
        .map(|n| n == 0)
        .unwrap_or(true);
    append_line(
        &state_dir.join("log.txt"),
        &format!("{role} hang phase={phase} stdin_eof={stdin_eof}"),
    );
    if let Ok(exe) = std::env::current_exe() {
        let pid_file = state_dir.join("grandchild.pid");
        let _ = Command::new(exe)
            .arg("--sleep-child")
            .arg(&pid_file)
            .spawn();
    }
    thread::sleep(Duration::from_secs(60));
}

fn maybe_sleep_ms(state_dir: &Path, file: &str, event_prefix: &str) {
    let Some(ms) = read_trimmed(&state_dir.join(file)).and_then(|s| s.parse::<u64>().ok()) else {
        return;
    };
    let events = state_dir.join("events.log");
    append_line(&events, &format!("{event_prefix}:start"));
    thread::sleep(Duration::from_millis(ms));
    append_line(&events, &format!("{event_prefix}:end"));
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--sleep-child") {
        if let Some(pid_path) = args.get(1) {
            let _ = fs::write(pid_path, format!("{}\n", std::process::id()));
        }
        thread::sleep(Duration::from_secs(60));
        return ExitCode::SUCCESS;
    }

    let state_dir = match std::env::var_os("FAKE_CLI_PM_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            eprintln!("FAKE_CLI_PM_DIR not set");
            return ExitCode::from(2);
        }
    };
    let role = role_from_exe();
    let log = state_dir.join("log.txt");

    match role.as_str() {
        "hyprlayer" => handle_hyprlayer(&state_dir, &log, &args),
        "brew" => handle_brew(&state_dir, &log, &args),
        "winget" => handle_winget(&state_dir, &log, &args),
        other => {
            append_line(&log, &format!("{other} {}", args.join(" ")));
            eprintln!("unexpected package manager invoked: {other}");
            ExitCode::from(1)
        }
    }
}

fn update_cli_config(mut mutate: impl FnMut(&mut serde_json::Value, &Path)) {
    let Some(cfg_path) = std::env::var_os("FAKE_CLI_CONFIG") else {
        return;
    };
    let cfg_path = PathBuf::from(cfg_path);
    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    let canonical = dunce::canonicalize(&cwd).unwrap_or(cwd);
    let lock_path = cfg_path.with_extension("lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path);
    if let Ok(ref f) = lock_file {
        let _ = f.lock();
    }
    if let Ok(raw) = fs::read_to_string(&cfg_path)
        && let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        mutate(&mut val, &canonical);
        if let Ok(bytes) = serde_json::to_vec_pretty(&val) {
            let _ = fs::write(&cfg_path, bytes);
        }
    }
}

fn handle_hyprlayer(state_dir: &Path, log: &Path, args: &[String]) -> ExitCode {
    let current =
        read_trimmed(&state_dir.join("current_version.txt")).unwrap_or_else(|| "1.6.4".into());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if arg_refs.as_slice() != ["--version"]
        && let Some(spec) = read_trimmed(&state_dir.join("startup_self_update.txt"))
        && let Some((mode, next_ver)) = spec.split_once(':')
    {
        append_line(log, &format!("hyprlayer {}", args.join(" ")));
        let _ = fs::write(
            state_dir.join("current_version.txt"),
            format!("{next_ver}\n"),
        );
        if mode == "once" {
            let _ = fs::remove_file(state_dir.join("startup_self_update.txt"));
        }
        println!("hyprlayer updated to {next_ver}, please re-run your command.");
        return ExitCode::SUCCESS;
    }
    match arg_refs.as_slice() {
        ["--version"] => {
            println!("hyprlayer {current} (e2e)");
            ExitCode::SUCCESS
        }
        ["self-update", "--check"] => {
            append_line(log, "hyprlayer self-update --check");
            maybe_sleep_ms(state_dir, "check_delay_ms.txt", "check");
            let available = read_trimmed(&state_dir.join("available_version.txt"))
                .unwrap_or_else(|| current.clone());
            if state_dir.join("tap_stale.flag").exists() || available == current {
                println!("hyprlayer is up to date ({current}).");
            } else {
                println!(
                    "Update available: {current} \u{2192} {available} (brew upgrade hyprlayer)"
                );
            }
            ExitCode::SUCCESS
        }
        ["self-update"] => {
            append_line(log, "hyprlayer self-update");
            if state_dir.join("upgrade_fail.flag").exists() {
                eprintln!("simulated self-update failure");
                return ExitCode::from(1);
            }
            let available = read_trimmed(&state_dir.join("available_version.txt"))
                .unwrap_or_else(|| current.clone());
            let _ = fs::write(
                state_dir.join("current_version.txt"),
                format!("{available}\n"),
            );
            println!("hyprlayer updated to {available}.");
            ExitCode::SUCCESS
        }
        ["ai", "status", "--json", "--read-only"] => {
            maybe_sleep_ms(state_dir, "ai_status_delay_ms.txt", "ai_status");
            println!(
                r#"{{"installed":true,"binaryVersion":"{current}","assetsVersion":"{current}","platforms":[]}}"#
            );
            ExitCode::SUCCESS
        }
        ["ai", "status", "--json", ..] => {
            append_line(log, "hyprlayer ai status --json");
            maybe_sleep_ms(state_dir, "ai_status_delay_ms.txt", "ai_status");
            println!(
                r#"{{"installed":true,"binaryVersion":"{current}","assetsVersion":"{current}","platforms":[]}}"#
            );
            ExitCode::SUCCESS
        }
        ["storage", "info", "--json"] => {
            println!(r#"{{"backend":"git","settings":{{}},"projectPath":"","schema":[]}}"#);
            ExitCode::SUCCESS
        }
        ["thoughts", "init", ..] => {
            append_line(log, &format!("hyprlayer {}", args.join(" ")));
            let dir_name = args
                .windows(2)
                .find(|w| w[0] == "--directory")
                .map(|w| w[1].as_str())
                .unwrap_or("repo");
            update_cli_config(|val, canonical| {
                let _ = fs::create_dir_all(canonical.join("thoughts").join("shared"));
                let key = canonical.display().to_string();
                if let Some(mappings) = val
                    .get_mut("thoughts")
                    .and_then(|t| t.get_mut("repoMappings"))
                    .and_then(|m| m.as_object_mut())
                {
                    mappings.insert(key, serde_json::Value::String(dir_name.to_string()));
                }
            });
            ExitCode::SUCCESS
        }
        ["thoughts", "uninit"] => {
            append_line(log, "hyprlayer thoughts uninit");
            update_cli_config(|val, canonical| {
                let _ = fs::remove_dir_all(canonical.join("thoughts"));
                let key = canonical.display().to_string();
                if let Some(mappings) = val
                    .get_mut("thoughts")
                    .and_then(|t| t.get_mut("repoMappings"))
                    .and_then(|m| m.as_object_mut())
                {
                    mappings.remove(&key);
                }
            });
            ExitCode::SUCCESS
        }
        _ => {
            append_line(log, &format!("hyprlayer {}", args.join(" ")));
            ExitCode::SUCCESS
        }
    }
}

fn handle_brew(state_dir: &Path, log: &Path, args: &[String]) -> ExitCode {
    append_line(log, &format!("brew {}", args.join(" ")));
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match arg_refs.as_slice() {
        ["update"] => {
            maybe_hang(state_dir, "brew", "update");
            let _ = fs::remove_file(state_dir.join("tap_stale.flag"));
            ExitCode::SUCCESS
        }
        ["fetch", "hyprlayer"] => {
            maybe_hang(state_dir, "brew", "fetch");
            ExitCode::SUCCESS
        }
        ["upgrade", "hyprlayer"] => {
            for var in [
                "HOMEBREW_NO_AUTO_UPDATE",
                "HOMEBREW_NO_INSTALL_CLEANUP",
                "HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK",
            ] {
                if std::env::var(var).ok().as_deref() != Some("1") {
                    eprintln!("brew upgrade missing {var}=1");
                    return ExitCode::from(1);
                }
            }
            maybe_hang(state_dir, "brew", "upgrade");
            if state_dir.join("upgrade_fail.flag").exists() {
                eprintln!("simulated brew upgrade failure");
                return ExitCode::from(1);
            }
            maybe_sleep_ms(state_dir, "upgrade_delay_ms.txt", "upgrade");
            if let Some(available) = read_trimmed(&state_dir.join("available_version.txt")) {
                let _ = fs::write(
                    state_dir.join("current_version.txt"),
                    format!("{available}\n"),
                );
            }
            ExitCode::SUCCESS
        }
        _ => ExitCode::from(1),
    }
}

fn handle_winget(state_dir: &Path, log: &Path, args: &[String]) -> ExitCode {
    append_line(log, &format!("winget {}", args.join(" ")));
    let required = [
        "upgrade",
        "--id",
        "BrightBlock.Hyprlayer",
        "--exact",
        "--silent",
        "--accept-package-agreements",
        "--accept-source-agreements",
        "--disable-interactivity",
    ];
    let available = read_trimmed(&state_dir.join("available_version.txt"));
    let version_pinned = available.as_deref().is_some_and(|want| {
        args.windows(2)
            .any(|pair| pair[0] == "--version" && pair[1] == want)
    });
    if !required.iter().all(|flag| args.iter().any(|a| a == flag)) || !version_pinned {
        eprintln!("winget invoked without required unattended/version flags: {args:?}");
        return ExitCode::from(1);
    }
    if state_dir.join("upgrade_fail.flag").exists() {
        eprintln!("simulated winget upgrade failure");
        return ExitCode::from(1);
    }
    if let Some(available) = read_trimmed(&state_dir.join("available_version.txt")) {
        let _ = fs::write(
            state_dir.join("current_version.txt"),
            format!("{available}\n"),
        );
    }
    ExitCode::SUCCESS
}
