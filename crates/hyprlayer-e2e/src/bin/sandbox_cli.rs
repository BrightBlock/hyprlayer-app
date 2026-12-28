//! The `hyprlayer` of a Windows sandbox; `hyprlayer_e2e::windows_cli` says what it lets through.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use hyprlayer_e2e::windows_cli::{Route, STORE_DIR, config_file, isolate, route};
use serde_json::{Value, json};

const REINSTALLED: &str = "e2e-reinstalled";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let words: Option<Vec<&str>> = args.iter().map(|arg| arg.to_str()).collect();
    let checked = match words
        .as_deref()
        .map_or(Route::Refuse, |words| route(words, &appdata()))
    {
        Route::Passthrough => Ok(()),
        Route::Status => {
            println!("{}", status());
            return ExitCode::SUCCESS;
        }
        Route::Reinstall => {
            if let Err(why) = reinstall() {
                eprintln!("the E2E sandbox failed `hyprlayer {args:?}`: {why}");
                return ExitCode::FAILURE;
            }
            println!("Agent files installed successfully.");
            return ExitCode::SUCCESS;
        }
        Route::Forward => prepare(words.as_deref().unwrap_or_default()),
        Route::Refuse => Err("it can write outside the sandbox".into()),
    };
    if let Err(why) = checked {
        eprintln!("the E2E sandbox refuses `hyprlayer {args:?}`: {why}");
        return ExitCode::FAILURE;
    }
    let cli = std::env::var_os("HYPRLAYER_E2E_REAL_CLI").expect("sandbox CLI path");
    let status = Command::new(cli).args(args).status().expect("run the CLI");
    std::process::exit(status.code().unwrap_or(1))
}

fn appdata() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").expect("sandbox AppData"))
}

fn config_dir() -> PathBuf {
    appdata().join("hyprlayer")
}

fn reinstall() -> Result<(), String> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join(REINSTALLED), "ok\n"))
        .map_err(|e| format!("marking {}: {e}", dir.display()))
}

fn status() -> Value {
    let version = std::env::var("HYPRLAYER_E2E_CLI_VERSION").expect("sandbox CLI version");
    let store = config_dir().join(STORE_DIR);
    let bundle = store.join(&version);
    let installed = bundle.is_dir() || config_dir().join(REINSTALLED).is_file();
    let assets_version = installed.then_some(version.as_str());
    json!({
        "agentTool": "Claude + Codex",
        "installed": installed,
        "location": store,
        "assetsVersion": assets_version,
        "binaryVersion": version,
        "desiredVersion": version,
        "platforms": [
            { "id": "claude", "name": "Claude Code", "installed": installed, "location": bundle.join("claude") },
            { "id": "codex", "name": "Codex", "installed": installed, "location": bundle.join("codex") },
        ],
        "providers": [
            { "id": "claude", "name": "Claude Code", "linked": installed },
            { "id": "codex", "name": "Codex", "linked": installed },
            { "id": "opencode", "name": "OpenCode", "linked": installed },
            { "id": "antigravity", "name": "Antigravity", "linked": installed },
        ],
        "conflicts": [],
        "edited": [],
    })
}

/// Makes the CLI's config safe to start under, or says why it can't be.
fn prepare(args: &[&str]) -> Result<(), String> {
    let store = config_dir().join("agents");
    if std::fs::read_dir(&store).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(format!(
            "{} holds a bundle the CLI would link",
            store.display()
        ));
    }
    let path = config_file(args, &appdata())?
        .map(PathBuf::from)
        .unwrap_or_else(|| config_dir().join("config.json"));
    let config = match std::fs::read(&path) {
        // The CLI skips its startup checks over a config it can't parse.
        Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
            Ok(config) => Some(config),
            Err(_) => return Ok(()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |age| age.as_secs() as i64);
    let Some(next) = isolate(config.as_ref(), now)? else {
        return Ok(());
    };
    let staged = path.with_extension(format!("e2e-{}", std::process::id()));
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&staged, format!("{next:#}\n")))
        .and_then(|()| std::fs::rename(&staged, &path))
        .map_err(|e| format!("writing {}: {e}", path.display()))
}
