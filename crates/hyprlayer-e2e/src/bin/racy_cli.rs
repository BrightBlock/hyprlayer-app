use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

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

fn read_delay_ms(state_dir: &Path, name: &str) -> u64 {
    read_trimmed(&state_dir.join(name))
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

fn load_config(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!({ "version": 4 }))
}

fn save_config(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if let Ok(bytes) = serde_json::to_vec_pretty(value)
        && fs::write(&tmp, bytes).is_ok()
    {
        let _ = fs::rename(&tmp, path);
    }
}

fn ai_status_json(config: &Value, version: &str) -> Value {
    let installed_ver = config
        .get("agentsInstalledVersion")
        .and_then(Value::as_str)
        .map(str::to_string);
    let installed = installed_ver.is_some();
    json!({
        "agentTool": "Claude + Codex",
        "installed": installed,
        "platforms": [
            { "id": "claude", "name": "Claude Code", "installed": installed },
            { "id": "codex", "name": "Codex", "installed": installed }
        ],
        "assetsVersion": installed_ver,
        "binaryVersion": version,
        "providers": [
            { "id": "claude", "linked": installed },
            { "id": "codex", "linked": installed },
            { "id": "opencode", "linked": installed },
            { "id": "antigravity", "linked": installed }
        ],
        "conflicts": [],
        "edited": []
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if arg_refs.as_slice() == ["--version"] {
        println!("hyprlayer 1.6.6 (racy-e2e)");
        return ExitCode::SUCCESS;
    }

    let Some(state_dir) = std::env::var_os("RACY_CLI_DIR").map(PathBuf::from) else {
        eprintln!("RACY_CLI_DIR not set");
        return ExitCode::from(2);
    };
    let Some(cfg_path) = std::env::var_os("RACY_CLI_CONFIG").map(PathBuf::from) else {
        eprintln!("RACY_CLI_CONFIG not set");
        return ExitCode::from(2);
    };

    let events = state_dir.join("events.log");
    let log = state_dir.join("log.txt");
    append_line(&log, &args.join(" "));

    match arg_refs.as_slice() {
        ["ai", "status", "--json", "--read-only"] => {
            append_line(&events, "ai_status_ro:start");
            let cfg = load_config(&cfg_path);
            println!("{}", ai_status_json(&cfg, "1.6.6"));
            append_line(&events, "ai_status_ro:end");
            ExitCode::SUCCESS
        }
        ["ai", "status", "--json"] => {
            let mut cfg = load_config(&cfg_path);
            append_line(&events, "ai_status_install:start");
            let delay = read_delay_ms(&state_dir, "reinstall_delay_ms.txt");
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            if state_dir.join("reinstall_fail.flag").exists() {
                append_line(&events, "ai_status_install:fail");
                eprintln!("simulated offline agent install failure");
                return ExitCode::from(1);
            }
            cfg["agentsInstalledVersion"] = json!("1.6.6");
            save_config(&cfg_path, &cfg);
            println!("{}", ai_status_json(&cfg, "1.6.6"));
            append_line(&events, "ai_status_install:end");
            ExitCode::SUCCESS
        }
        ["ai", "reinstall", ..] => {
            let mut cfg = load_config(&cfg_path);
            append_line(&events, "reinstall:start");
            let delay = read_delay_ms(&state_dir, "reinstall_delay_ms.txt");
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            if state_dir.join("reinstall_fail.flag").exists() {
                append_line(&events, "reinstall:fail");
                eprintln!("simulated offline agent reinstall failure");
                return ExitCode::from(1);
            }
            cfg["agentsInstalledVersion"] = json!("1.6.6");
            save_config(&cfg_path, &cfg);
            println!("Installed agent files 1.6.6");
            append_line(&events, "reinstall:end");
            ExitCode::SUCCESS
        }
        ["ai", "resolve", "--json", ..] => {
            let mut cfg = load_config(&cfg_path);
            append_line(&events, "resolve:start");
            let delay = read_delay_ms(&state_dir, "resolve_delay_ms.txt");
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            if state_dir.join("resolve_hold.flag").exists() {
                let release = state_dir.join("resolve_release.flag");
                let deadline = std::time::Instant::now() + Duration::from_secs(15);
                while !release.exists() && std::time::Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(25));
                }
            }
            cfg["agentsInstalledVersion"] = json!("1.6.6");
            save_config(&cfg_path, &cfg);
            println!(
                "{}",
                json!({ "replaced": [], "kept": [], "installed": true, "conflicts": [] })
            );
            append_line(&events, "resolve:end");
            ExitCode::SUCCESS
        }
        ["thoughts", "init", ..] => {
            let mut cfg = load_config(&cfg_path);
            append_line(&events, "thoughts_init:start");
            let delay = read_delay_ms(&state_dir, "thoughts_init_delay_ms.txt");
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            let dir_name = args
                .windows(2)
                .find(|w| w[0] == "--directory")
                .map(|w| w[1].as_str())
                .unwrap_or("repo");
            let profile = args
                .windows(2)
                .find(|w| w[0] == "--profile")
                .map(|w| w[1].as_str());
            let Ok(cwd) = std::env::current_dir() else {
                return ExitCode::from(1);
            };
            let canonical = dunce::canonicalize(&cwd).unwrap_or(cwd);
            let _ = fs::create_dir_all(canonical.join("thoughts").join("shared"));

            let clobber_once = state_dir.join("clobber_once.flag");
            let clobber_always = state_dir.join("clobber_always.flag");
            let clobbered = if clobber_once.exists() {
                let _ = fs::remove_file(&clobber_once);
                true
            } else {
                clobber_always.exists()
            };

            if !clobbered {
                let entry = match profile {
                    Some(p) => json!({ "repo": dir_name, "profile": p }),
                    None => json!(dir_name),
                };
                if let Some(mappings) = cfg
                    .get_mut("thoughts")
                    .and_then(|t| t.get_mut("repoMappings"))
                    .and_then(Value::as_object_mut)
                {
                    mappings.insert(canonical.display().to_string(), entry);
                }
            }
            save_config(&cfg_path, &cfg);
            append_line(&events, "thoughts_init:end");
            ExitCode::SUCCESS
        }
        ["thoughts", "sync", ..] => {
            append_line(&events, "thoughts_sync:start");
            let delay = read_delay_ms(&state_dir, "sync_delay_ms.txt");
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            if state_dir.join("sync_git_child.flag").exists() {
                if let Ok(mut child) = std::process::Command::new("git")
                    .args(["hash-object", "--stdin"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    let stdin = child.stdin.take();
                    append_line(&events, "thoughts_sync:git_child");
                    let release = state_dir.join("sync_release.flag");
                    let deadline = std::time::Instant::now() + Duration::from_secs(20);
                    while !release.exists() && std::time::Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(25));
                    }
                    drop(stdin);
                    let _ = child.wait();
                }
            } else if state_dir.join("sync_hold.flag").exists() {
                let release = state_dir.join("sync_release.flag");
                let deadline = std::time::Instant::now() + Duration::from_secs(20);
                while !release.exists() && std::time::Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(25));
                }
            }
            println!("Synced thoughts");
            append_line(&events, "thoughts_sync:end");
            ExitCode::SUCCESS
        }
        ["thoughts", "uninit"] => {
            let mut cfg = load_config(&cfg_path);
            let Ok(cwd) = std::env::current_dir() else {
                return ExitCode::from(1);
            };
            let canonical = dunce::canonicalize(&cwd).unwrap_or(cwd);
            let _ = fs::remove_dir_all(canonical.join("thoughts"));
            if let Some(mappings) = cfg
                .get_mut("thoughts")
                .and_then(|t| t.get_mut("repoMappings"))
                .and_then(Value::as_object_mut)
            {
                mappings.remove(&canonical.display().to_string());
            }
            save_config(&cfg_path, &cfg);
            ExitCode::SUCCESS
        }
        ["thoughts", "profile", "create", name, ..] => {
            let mut cfg = load_config(&cfg_path);
            let repo = args
                .windows(2)
                .find(|w| w[0] == "--repo")
                .map(|w| w[1].as_str())
                .unwrap_or("");
            if let Some(profiles) = cfg
                .get_mut("thoughts")
                .and_then(|t| t.get_mut("profiles"))
                .and_then(Value::as_object_mut)
            {
                profiles.insert(
                    (*name).to_string(),
                    json!({
                        "backend": {
                            "kind": "git",
                            "thoughtsRepo": repo,
                            "reposDir": "repos",
                            "globalDir": "global"
                        }
                    }),
                );
            }
            save_config(&cfg_path, &cfg);
            ExitCode::SUCCESS
        }
        ["storage", "info", "--json"] => {
            let cfg = load_config(&cfg_path);
            let cwd = std::env::current_dir()
                .ok()
                .map(|p| dunce::canonicalize(&p).unwrap_or(p))
                .unwrap_or_default();
            let mapped = cfg
                .get("thoughts")
                .and_then(|t| t.get("repoMappings"))
                .and_then(|m| m.get(&cwd.display().to_string()))
                .and_then(|v| v.as_str().or_else(|| v.get("repo").and_then(Value::as_str)))
                .map(str::to_string);
            println!(
                "{}",
                json!({
                    "backend": "git",
                    "settings": {},
                    "projectPath": cwd.display().to_string(),
                    "mappedName": mapped,
                    "schema": []
                })
            );
            ExitCode::SUCCESS
        }
        ["self-update", "--check"] => {
            println!("hyprlayer is up to date (1.6.6).");
            ExitCode::SUCCESS
        }
        _ => ExitCode::SUCCESS,
    }
}
