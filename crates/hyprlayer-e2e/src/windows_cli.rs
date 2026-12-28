//! What every Windows sandbox runs as `hyprlayer` (`bin/sandbox_cli.rs`). The released CLI
//! asks Known Folders for the user profile, ignoring `USERPROFILE`, so a command can write the
//! real `~/.claude`, `~/.codex` and `~/.agents`. Only commands listed here reach it.

use std::path::{Component, Path};

use serde_json::{Value, json};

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
    Reinstall,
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
        ["ai", "status", rest @ ..]
            if rest.contains(&"--json")
                && rest
                    .iter()
                    .all(|arg| matches!(*arg, "--json" | "--read-only")) =>
        {
            Route::Status
        }
        ["ai", "reinstall", rest @ ..] if valid_reinstall_args(rest) => Route::Reinstall,
        // Without these the CLI prompts, offering a thoughts repo in the real profile.
        ["thoughts", "init", ..] if !has(&["--yes", "-y"]) => Route::Refuse,
        // Switching a profile to git defaults its thoughts repo to the real `~/thoughts`.
        ["thoughts", "init", ..] if has(&["--backend"]) => Route::Refuse,
        ["thoughts", "profile", "create", ..] if !has(&["--repo"]) => Route::Refuse,
        ["ai", "versions", ..]
        | ["storage", "info", ..]
        | [
            "thoughts",
            "init" | "uninit" | "sync" | "status" | "config" | "profile",
            ..,
        ] => Route::Forward,
        _ => Route::Refuse,
    }
}

fn valid_reinstall_args(args: &[&str]) -> bool {
    let mut iter = args.iter().copied();
    while let Some(arg) = iter.next() {
        match arg {
            "-f" | "--force" | "--unpin" => {}
            "--version" | "--config-file" => {
                if iter.next().is_none() {
                    return false;
                }
            }
            a if a.starts_with("--version=") || a.starts_with("--config-file=") => {}
            _ => return false,
        }
    }
    true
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
