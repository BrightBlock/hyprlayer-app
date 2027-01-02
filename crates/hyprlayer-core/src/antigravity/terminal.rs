use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::inject::{
    antigravity_settings, include_pre_tool_use, pty_launch_args, pty_launch_dir_plan,
};
use crate::contract::files::mtime_ms;
use crate::contract::terminal::{
    MidTurnWait, SessionMode, TerminalHookInputs, TerminalHooks, TerminalPaths,
    TerminalSessionSpec, TerminalSupport, has_settings_arg, owned_args,
};

const CAPTURE_SKEW_MS: f64 = 2000.0;

// WHY: `agy --mode` accepts only accept-edits, auto, plan; default and dontAsk go via `--settings`.
fn map_permission_mode(mode: &str) -> Option<&str> {
    match mode {
        "acceptEdits" => Some("accept-edits"),
        "auto" => Some("auto"),
        "plan" => Some("plan"),
        _ => None,
    }
}

pub const TERMINAL: TerminalSupport = TerminalSupport {
    engine_id: "antigravity",
    default_command: "agy",
    composer_harness: None,
    session: TerminalSessionSpec {
        mode: SessionMode::Capture,
        fresh: None,
        resume_by_id: Some(|id| owned_args(&["--conversation", id])),
        resume_latest: &["--continue"],
        bypass: &["--dangerously-skip-permissions"],
        model: Some("--model"),
        permission_mode: Some("--mode"),
        effort: Some("--effort"),
        map_permission_mode,
    },
    checks_session_on_disk: true,
    carries_stage: false,
    // WHY: what antigravity does with text typed mid-turn is unproven.
    mid_turn_wait: MidTurnWait::Always,
    type_leading_command: false,
    idle_needs_quiet_spell: false,
    starting_quiet_spell_ready: false,
    auto_approves_plan_mcp: false,
    screen_read: true,
    reads_task_log: false,
    watches_startup_screen: false,
    supports_remote_app_server: false,
    probes_version_for_hooks: true,
    supports_terminal_helpers: false,
    switches_mode_in_place: false,
    hook_args,
    capture,
    saved,
    session_path,
};

pub fn hook_args(input: &TerminalHookInputs<'_>) -> Option<TerminalHooks> {
    if has_settings_arg(input.engine_args) {
        tracing::info!(
            "{} launches unhooked: its args carry their own --settings",
            input.engine_id
        );
        return None;
    }
    let settings = antigravity_settings(
        input.ctl,
        input.home,
        input.session_permission_mode,
        input.session_bypass,
    )
    .to_string();
    let settings_path = match input.fs.write_file("settings.json", settings.as_bytes()) {
        Ok(path) => path,
        Err(e) => {
            tracing::warn!(
                "antigravity launches without --settings: cannot write launch settings: {e}"
            );
            return None;
        }
    };
    let include_pre_tool_use = include_pre_tool_use(input.detected_version);
    let plugin_skill = input
        .plugin_dir
        .and_then(|dir| std::fs::read(dir.join("skills/orchestrate/SKILL.md")).ok());
    let plan = pty_launch_dir_plan(
        input.ctl,
        include_pre_tool_use,
        input.identity_env,
        plugin_skill.as_deref(),
    );
    let mut required_err = None;
    for file in &plan.required_files {
        if let Err(e) = input.fs.write_subpath(&file.rel_path, &file.bytes)
            && required_err.is_none()
        {
            required_err = Some(e);
        }
    }
    for file in &plan.optional_files {
        let _ = input.fs.write_subpath(&file.rel_path, &file.bytes);
    }
    let worktree_alias = input
        .fs
        .link_subpath(Path::new(plan.worktree_alias_rel), input.worktree);
    let hyprlayer_mcp = required_err.is_none() && worktree_alias.is_ok();
    let add_dirs = match (required_err, worktree_alias) {
        (None, Ok(alias)) => alias
            .parent()
            .map(|root| (alias.clone(), root.join(plan.config_dir_rel))),
        (Some(e), _) | (None, Err(e)) => {
            tracing::warn!(
                "antigravity launches without hooks/MCP dir: cannot write launch files: {e}"
            );
            None
        }
    };
    let args = pty_launch_args(
        &settings_path,
        add_dirs.as_ref().map(|(a, c)| (a.as_path(), c.as_path())),
    );
    Some(TerminalHooks {
        args,
        env: Vec::new(),
        hyprlayer_mcp,
    })
}

pub fn capture(paths: &TerminalPaths<'_>, after_ms: f64, exclude: &[String]) -> Option<String> {
    let base = paths.home?.join(".gemini").join("antigravity-cli");
    let root = base.join("brain");
    let cutoff = after_ms - CAPTURE_SKEW_MS;
    let Ok(rd) = std::fs::read_dir(&root) else {
        return None;
    };
    let mut candidates: Vec<(f64, String)> = rd
        .flatten()
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || exclude.iter().any(|e| e == &name) {
                return None;
            }
            let path = entry.path();
            let dir_mtime = mtime_ms(&path)?;
            let transcript_mtime = mtime_ms(
                &path
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl"),
            );
            let mtime = transcript_mtime.map_or(dir_mtime, |t| t.max(dir_mtime));
            (mtime >= cutoff).then_some((mtime, name))
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    if let Some(worktree) = paths.worktree {
        // WHY: require a match in conversation_summaries.db and never fall back to another workspace's conversation.
        let matched = antigravity_workspace_ids(&base, worktree)?;
        return candidates
            .into_iter()
            .find(|(_, id)| matched.contains(id))
            .map(|(_, id)| id);
    }
    candidates.into_iter().next().map(|(_, id)| id)
}

pub fn session_path(_paths: &TerminalPaths<'_>, _session_id: &str) -> Option<PathBuf> {
    None
}

pub fn saved(paths: &TerminalPaths<'_>, session_id: &str) -> bool {
    let Some(home) = paths.home else {
        return false;
    };
    let root = home.join(".gemini").join("antigravity-cli");
    root.join("brain").join(session_id).is_dir()
        || root
            .join("conversations")
            .join(format!("{session_id}.db"))
            .is_file()
}

fn antigravity_workspace_ids(base: &Path, worktree: &str) -> Option<HashSet<String>> {
    use rusqlite::{Connection, OpenFlags};

    let db_path = base.join("conversation_summaries.db");
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    let mut stmt = conn
        .prepare("SELECT conversation_id, workspace_uris FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT 200")
        .ok()?;
    let want = canonical_workspace(worktree);
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?;
    Some(
        rows.flatten()
            .filter(|(_, uris)| workspace_uris_match(uris, &want))
            .map(|(id, _)| id)
            .collect(),
    )
}

fn canonical_workspace(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
        .trim_end_matches('/')
        .to_string()
}

fn workspace_uris_match(uris_json: &str, want: &str) -> bool {
    let Ok(uris) = serde_json::from_str::<Vec<String>>(uris_json) else {
        return false;
    };
    uris.iter().any(|uri| {
        let raw = uri.trim_prefix("file://");
        let decoded = percent_decode(raw);
        let stripped = decoded.trim_end_matches('/');
        stripped == want || canonical_workspace(stripped) == want
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
