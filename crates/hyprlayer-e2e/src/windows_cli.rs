//! What every Windows sandbox runs as `hyprlayer` (`bin/sandbox_cli.rs`). The released CLI
//! asks Known Folders for the user profile, ignoring `USERPROFILE`, so a command can write the
//! real `~/.claude`, `~/.codex` and `~/.agents`. Only commands listed here reach it.

use std::path::{Component, Path};

use serde_json::{json, Value};

/// Where a Windows sandbox seeds the agent bundle, under the CLI's config dir. Not the CLI's own
/// `agents` store: finding a bundle there, its startup repair links it into the real profile.
pub const STORE_DIR: &str = "e2e-agents";

/// How old `lastAgentCheck` may get before it is moved up. The CLI skips agent setup for a day.
const RECHECK_SECS: i64 = 60 * 60;

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// Answered or refused before the CLI's startup checks, so it runs as is.
    Passthrough,
    /// `ai status --json`, answered from the sandbox.
    Status,
    /// Runs startup checks, so only against a config [`isolate`] has made safe.
    Forward,
    Refuse,
}

/// `appdata` is the sandbox's `APPDATA`, the only place a `--config-file` may name.
pub fn route(args: &[&str], appdata: &Path) -> Route {
    // The CLI expands `~` through Known Folders too.
    let tilde = args.iter().any(|arg| {
        let value = arg.split_once('=').map_or(*arg, |(_, value)| value);
        value.starts_with('~')
    });
    let has = |flags: &[&str]| {
        args.iter().any(|arg| {
            arg.split('=')
                .next()
                .is_some_and(|flag| flags.contains(&flag))
        })
    };
    match args {
        _ if tilde => Route::Refuse,
        // `prepare` rewrites the config it names, so it must be the sandbox's.
        _ if config_file(args, appdata).is_err() => Route::Refuse,
        ["--version" | "-V" | "--help" | "-h", ..] | ["self-update", "--check"] => {
            Route::Passthrough
        }
        ["ai", "status", "--json"] => Route::Status,
        // Without these the CLI prompts, offering a thoughts repo in the real profile.
        ["thoughts", "init", ..] if !has(&["--yes", "-y"]) => Route::Refuse,
        // Switching a profile to git defaults its thoughts repo to the real `~/thoughts`.
        ["thoughts", "init", ..] if has(&["--backend"]) => Route::Refuse,
        ["thoughts", "profile", "create", ..] if !has(&["--repo"]) => Route::Refuse,
        ["ai", "versions", ..]
        | ["storage", "info", ..]
        | ["thoughts", "init" | "uninit" | "sync" | "status" | "config" | "profile", ..] => {
            Route::Forward
        }
        _ => Route::Refuse,
    }
}

/// The `--config-file` given, if any: `Err` unless it is one absolute path inside `appdata`.
pub fn config_file<'a>(args: &[&'a str], appdata: &Path) -> Result<Option<&'a Path>, String> {
    let given: Vec<Option<&str>> = args
        .iter()
        .enumerate()
        .filter_map(|(ix, arg)| match arg.strip_prefix("--config-file") {
            Some("") => Some(args.get(ix + 1).copied()),
            Some(rest) => rest.strip_prefix('=').map(Some),
            None => None,
        })
        .collect();
    match *given.as_slice() {
        [] => Ok(None),
        [Some(file)] if inside(Path::new(file), appdata) => Ok(Some(Path::new(file))),
        [Some(file)] => Err(format!(
            "--config-file {file} is outside the sandbox's {}",
            appdata.display()
        )),
        [None] => Err("--config-file names no file".into()),
        _ => Err("--config-file is given more than once".into()),
    }
}

fn inside(file: &Path, dir: &Path) -> bool {
    file.is_absolute()
        && file.starts_with(dir)
        && !file.components().any(|part| part == Component::ParentDir)
}

/// The CLI config under which its startup checks leave the real profile alone: agent setup backed
/// off, and telemetry off so no Stop hook goes into `~/.claude/settings.json`. `None` when
/// `config` already is one.
pub fn isolate(config: Option<&Value>, now: i64) -> Result<Option<Value>, &'static str> {
    let seed: Value = serde_json::from_str(crate::sandbox::CLI_CONFIG).expect("CLI_CONFIG is JSON");
    let mut next = config.unwrap_or(&seed).clone();
    let fields = next.as_object_mut().ok_or("the config is not an object")?;
    if fields.get("thoughts").is_some_and(names_the_home) {
        return Err("the thoughts config names a `~` path");
    }
    for key in ["disableUpdateCheck", "autoUpdate"] {
        fields.entry(key).or_insert_with(|| seed[key].clone());
    }
    let opted_out = fields
        .get("telemetry")
        .is_some_and(|t| t["mode"] == "off" && t["installationId"].is_string());
    if !opted_out {
        fields.insert("telemetry".into(), seed["telemetry"].clone());
    }
    let backed_off = fields
        .get("lastAgentCheck")
        .and_then(Value::as_i64)
        .is_some_and(|at| (0..RECHECK_SECS).contains(&(now - at)));
    if !backed_off {
        fields.insert("lastAgentCheck".into(), json!(now));
    }
    Ok((config != Some(&next)).then_some(next))
}

fn names_the_home(value: &Value) -> bool {
    match value {
        Value::String(text) => text.starts_with('~'),
        Value::Array(items) => items.iter().any(names_the_home),
        Value::Object(fields) => fields.values().any(names_the_home),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{config_file, isolate, route, Route};
    use serde_json::json;

    fn appdata() -> PathBuf {
        std::env::temp_dir()
            .join("sandbox")
            .join("AppData")
            .join("Roaming")
    }

    fn text(path: &Path) -> &str {
        path.to_str().expect("a UTF-8 temp dir")
    }

    #[test]
    fn only_listed_commands_reach_the_cli() {
        let cases: &[(&[&str], Route)] = &[
            (&["--version"], Route::Passthrough),
            (&["self-update", "--check"], Route::Passthrough),
            (&["ai", "status", "--json"], Route::Status),
            (
                &["ai", "versions", "--json", "--limit", "20"],
                Route::Forward,
            ),
            (&["storage", "info", "--json"], Route::Forward),
            (
                &["thoughts", "init", "--yes", "--directory", "x"],
                Route::Forward,
            ),
            (
                &["thoughts", "init", "-y", "--directory", "x"],
                Route::Forward,
            ),
            (
                &[
                    "thoughts",
                    "init",
                    "-y",
                    "--directory",
                    "x",
                    "--backend",
                    "git",
                ],
                Route::Refuse,
            ),
            (&["thoughts", "sync", "-m", "note"], Route::Forward),
            (
                &["thoughts", "profile", "create", "p", "--repo", "C:\\t"],
                Route::Forward,
            ),
            (
                &["thoughts", "profile", "create", "p", "--repo", "~/t"],
                Route::Refuse,
            ),
            (
                &["thoughts", "profile", "create", "p", "--repo=~/t"],
                Route::Refuse,
            ),
            (&["thoughts", "profile", "create", "p"], Route::Refuse),
            (&["thoughts", "init"], Route::Refuse),
            (
                &["thoughts", "init", "--yes", "--backend", "git"],
                Route::Refuse,
            ),
            (
                &["thoughts", "init", "--yes", "--backend=git"],
                Route::Refuse,
            ),
            (&["ai", "status"], Route::Refuse),
            (&["ai", "reinstall"], Route::Refuse),
            (&["self-update"], Route::Refuse),
            (&["telemetry", "on"], Route::Refuse),
            (&[], Route::Refuse),
        ];
        for (args, expected) in cases {
            assert_eq!(&route(args, &appdata()), expected, "{args:?}");
        }
    }

    #[test]
    fn only_a_config_file_in_the_sandboxs_appdata_reaches_the_cli() {
        let appdata = appdata();
        let ours = appdata.join("hyprlayer").join("config.json");
        let real = std::env::temp_dir()
            .join("real")
            .join("AppData")
            .join("Roaming")
            .join("hyprlayer")
            .join("config.json");
        let escaped = appdata
            .join("..")
            .join("..")
            .join("real")
            .join("config.json");
        let joined = format!("--config-file={}", text(&ours));
        let init = |extra: &[&str]| {
            let args: Vec<&str> = ["thoughts", "init", "--yes", "--directory", "x"]
                .iter()
                .chain(extra)
                .copied()
                .collect();
            route(&args, &appdata)
        };

        assert_eq!(init(&["--config-file", text(&ours)]), Route::Forward);
        assert_eq!(init(&[&joined]), Route::Forward);
        assert_eq!(init(&["--config-file", text(&real)]), Route::Refuse);
        assert_eq!(init(&["--config-file", text(&escaped)]), Route::Refuse);
        assert_eq!(init(&["--config-file", "config.json"]), Route::Refuse);
        assert_eq!(init(&["--config-file"]), Route::Refuse);
        assert_eq!(
            init(&["--config-file", text(&ours), "--config-file", text(&real)]),
            Route::Refuse
        );
        assert_eq!(
            route(&["--version", "--config-file", text(&real)], &appdata),
            Route::Refuse
        );
        assert_eq!(
            config_file(&["thoughts", "sync", &joined], &appdata),
            Ok(Some(ours.as_path()))
        );
        assert_eq!(config_file(&["thoughts", "sync"], &appdata), Ok(None));
    }

    #[test]
    fn a_config_is_made_safe_once() {
        let app_written = json!({ "version": 4, "thoughts": { "user": "e2e" } });
        let safe = isolate(Some(&app_written), 10_000)
            .expect("isolate")
            .expect("rewritten");
        assert_eq!(safe["lastAgentCheck"], 10_000);
        assert_eq!(safe["telemetry"]["mode"], "off");
        assert_eq!(safe["disableUpdateCheck"], true);
        assert_eq!(safe["thoughts"], app_written["thoughts"]);
        assert_eq!(isolate(Some(&safe), 10_060), Ok(None));
        let later = isolate(Some(&safe), 20_000)
            .expect("isolate")
            .expect("moved up");
        assert_eq!(later["lastAgentCheck"], 20_000);
        assert!(isolate(None, 10_000).expect("isolate").is_some());
    }

    #[test]
    fn a_thoughts_path_in_the_home_is_refused() {
        let config = json!({ "thoughts": { "backend": { "thoughtsRepo": "~/thoughts" } } });
        assert!(isolate(Some(&config), 0).is_err());
    }
}
