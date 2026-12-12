use std::env;
use std::path::Path;

use crate::runtime::agent_control::AGENT_ENV;

const PATH_LIST_VARS: &[&str] = &[
    "PATH",
    "LD_LIBRARY_PATH",
    "PYTHONPATH",
    "PERLLIB",
    "PERL5LIB",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
    "QT_PLUGIN_PATH",
    "GTK_PATH",
    "GST_PLUGIN_SYSTEM_PATH",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
    "GSETTINGS_SCHEMA_DIR",
    "GIO_EXTRA_MODULES",
];

const APPDIR_VALUE_VARS: &[&str] = &[
    "PYTHONHOME",
    "GTK_DATA_PREFIX",
    "GTK_EXE_PREFIX",
    "GTK_IM_MODULE_FILE",
    "GDK_PIXBUF_MODULE_FILE",
];

const ALWAYS_UNSET: &[&str] = &[
    "APPDIR",
    "APPIMAGE",
    "ARGV0",
    "OWD",
    "APPIMAGE_GTK_THEME",
    "PYTHONDONTWRITEBYTECODE",
    "GDK_BACKEND",
    "GTK_THEME",
];

/// The markers a claude session exports to its shells; inherited, they make a spawned claude a child session that saves no transcript.
pub const CLAUDE_SESSION_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_STARTER_MAY_HOLD_CONNECTOR_FILE",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
];

/// Env edits every spawned child gets: AppImage leaks undone, and an outer claude session's markers
/// and an outer hyprlayer agent's identity removed. A spawn that is an agent sets its own after.
pub fn child_env_overrides() -> Vec<(String, Option<String>)> {
    let mut out = match env::var_os("APPDIR") {
        Some(appdir) if !appdir.is_empty() => {
            overrides_for(&appdir.to_string_lossy(), |key| env::var(key).ok())
        }
        _ => Vec::new(),
    };
    out.extend(session_markers(|key| env::var_os(key).is_some()));
    out
}

fn session_markers(
    present: impl Fn(&str) -> bool,
) -> impl Iterator<Item = (String, Option<String>)> {
    CLAUDE_SESSION_ENV
        .iter()
        .chain(&AGENT_ENV)
        .filter(move |key| present(key))
        .map(|key| ((*key).to_string(), None))
}

fn overrides_for(
    appdir: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();

    for key in PATH_LIST_VARS {
        let Some(value) = lookup(key) else { continue };
        let kept: Vec<&str> = value
            .split(':')
            .filter(|entry| !entry.is_empty() && !is_under(entry, appdir))
            .collect();
        if kept.len() == value.split(':').filter(|e| !e.is_empty()).count() {
            continue;
        }
        out.push((
            (*key).to_string(),
            (!kept.is_empty()).then(|| kept.join(":")),
        ));
    }

    for key in APPDIR_VALUE_VARS {
        if lookup(key).is_some_and(|value| is_under(&value, appdir)) {
            out.push(((*key).to_string(), None));
        }
    }

    for key in ALWAYS_UNSET {
        if lookup(key).is_some() {
            out.push(((*key).to_string(), None));
        }
    }

    out
}

pub fn is_appdir_path(path: &Path) -> bool {
    env::var_os("APPDIR")
        .is_some_and(|appdir| !appdir.is_empty() && path.starts_with(Path::new(&appdir)))
}

fn is_under(path: &str, appdir: &str) -> bool {
    Path::new(path).starts_with(Path::new(appdir))
}

pub fn scrub_std(cmd: &mut std::process::Command) {
    for (key, value) in child_env_overrides() {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
}

pub fn scrub_tokio(cmd: &mut tokio::process::Command) {
    for (key, value) in child_env_overrides() {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
}
