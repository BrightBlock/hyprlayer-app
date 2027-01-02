use std::io::BufRead;
use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode};

use crate::contract::files::recent_jsonl;
use crate::contract::terminal::{
    MidTurnWait, SessionMode, TerminalHookInputs, TerminalHooks, TerminalPaths,
    TerminalSessionSpec, TerminalSupport, has_settings_arg, identity_permission_mode, owned_args,
};
use crate::mcp_tools::{MCP_SERVER, mcp_env};
#[cfg(not(windows))]
use crate::process::sh_quote;
use crate::shell::toml_literal;

pub const CODEX_HOOK_EVENTS: [&str; 8] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "Stop",
    "Interrupt",
    "SessionEnd",
];

// WHY: sits above the 600 s cap on a wait.
const MCP_TOOL_TIMEOUT_SECS: u32 = 610;
const CAPTURE_SKEW_MS: f64 = 2000.0;

pub const TERMINAL: TerminalSupport = TerminalSupport {
    engine_id: "codex",
    default_command: "codex",
    composer_harness: Some(Harness::Codex),
    session: TerminalSessionSpec {
        mode: SessionMode::ExecMint,
        fresh: Some(|id| owned_args(&["resume", id])),
        resume_by_id: Some(|id| owned_args(&["resume", id])),
        resume_latest: &["resume", "--last"],
        bypass: &["--dangerously-bypass-approvals-and-sandbox"],
        model: Some("--model"),
        permission_mode: None,
        effort: None,
        map_permission_mode: identity_permission_mode,
    },
    checks_session_on_disk: true,
    carries_stage: false,
    mid_turn_wait: MidTurnWait::Never,
    type_leading_command: false,
    // WHY: reads idle on a composer it then draws a startup dialog over, and Enter answers that dialog.
    idle_needs_quiet_spell: true,
    starting_quiet_spell_ready: true,
    auto_approves_plan_mcp: false,
    screen_read: false,
    reads_task_log: false,
    watches_startup_screen: false,
    supports_remote_app_server: true,
    probes_version_for_hooks: false,
    supports_terminal_helpers: false,
    switches_mode_in_place: false,
    hook_args,
    capture,
    saved,
    session_path,
};

fn codex_shell_quote(s: &str) -> String {
    #[cfg(windows)]
    {
        format!("'{}'", s.replace('\'', "''"))
    }
    #[cfg(not(windows))]
    {
        sh_quote(s)
    }
}

fn codex_invoke(ctl: &str) -> String {
    #[cfg(windows)]
    {
        format!("& {}", codex_shell_quote(ctl))
    }
    #[cfg(not(windows))]
    {
        codex_shell_quote(ctl)
    }
}

pub fn codex_hook_args(ctl: &Path) -> Option<Vec<String>> {
    let ctl = codex_invoke(ctl.to_str()?);
    CODEX_HOOK_EVENTS
        .iter()
        .map(|event| {
            let command = toml_literal(&format!("{ctl} hook codex {event}"))?;
            Some([
                "-c".to_string(),
                format!("hooks.{event}=[{{hooks=[{{type='command',command={command}}}]}}]"),
            ])
        })
        .collect::<Option<Vec<_>>>()
        .map(|pairs| pairs.into_iter().flatten().collect())
}

pub fn codex_mcp_args(
    ctl: &Path,
    identity_env: &[(String, String)],
    read_only: bool,
) -> Option<Vec<String>> {
    let args = if read_only {
        "['mcp','--read-only']"
    } else {
        "['mcp']"
    };
    let env = mcp_env(identity_env)
        .map(|(k, v)| Some(format!("{k}={}", toml_literal(v)?)))
        .collect::<Option<Vec<_>>>()?
        .join(",");
    let key = format!("mcp_servers.{MCP_SERVER}");
    let pairs = [
        format!("{key}.command={}", toml_literal(ctl.to_str()?)?),
        format!("{key}.args={args}"),
        format!("{key}.env={{{env}}}"),
        format!("{key}.default_tools_approval_mode='approve'"),
        format!("{key}.tool_timeout_sec={MCP_TOOL_TIMEOUT_SECS}"),
    ];
    Some(
        pairs
            .into_iter()
            .flat_map(|pair| ["-c".to_string(), pair])
            .collect(),
    )
}

pub fn hook_args(input: &TerminalHookInputs<'_>) -> Option<TerminalHooks> {
    if has_settings_arg(input.engine_args) {
        tracing::info!(
            "{} launches unhooked: its args carry their own --settings",
            input.engine_id
        );
        return None;
    }
    if !input.codex_hooks_supported {
        return None;
    }
    let Some(hooks) = codex_hook_args(input.ctl) else {
        tracing::info!(
            "codex launches unhooked: {} cannot be encoded in a hook command",
            input.ctl.display()
        );
        return None;
    };
    let read_only = input.mode != PermissionMode::BypassPermissions;
    let mut args = codex_mcp_args(input.ctl, input.identity_env, read_only).unwrap_or_else(|| {
        tracing::info!("codex launches without MCP: a value cannot be a TOML literal");
        Vec::new()
    });
    let hyprlayer_mcp = !args.is_empty();
    args.extend(hooks);
    // WHY: the plan tool fills Tasks and is off by default.
    args.extend(["-c", super::driver::UPDATE_PLAN_CONFIG].map(String::from));
    Some(TerminalHooks {
        args,
        env: Vec::new(),
        hyprlayer_mcp,
    })
}

fn codex_session_meta(file: &Path) -> Option<(String, String)> {
    let f = std::fs::File::open(file).ok()?;
    let mut first = String::new();
    std::io::BufReader::new(f).read_line(&mut first).ok()?;
    let v: serde_json::Value = serde_json::from_str(first.trim()).ok()?;
    let payload = v.get("payload")?;
    let id = payload.get("session_id")?.as_str()?.to_string();
    let cwd = payload.get("cwd")?.as_str()?.to_string();
    Some((id, cwd))
}

pub fn capture(paths: &TerminalPaths<'_>, after_ms: f64, exclude: &[String]) -> Option<String> {
    let root = paths.codex_home?.join("sessions");
    let cutoff = after_ms - CAPTURE_SKEW_MS;
    let mut best: Option<(f64, String)> = None;
    for (file, mtime) in recent_jsonl(&root, 4, cutoff) {
        let Some((id, cwd)) = codex_session_meta(&file) else {
            continue;
        };
        if paths.worktree.is_some_and(|w| w != cwd) || exclude.iter().any(|e| e == &id) {
            continue;
        }
        if best.as_ref().is_none_or(|(m, _)| mtime > *m) {
            best = Some((mtime, id));
        }
    }
    best.map(|(_, id)| id)
}

pub(crate) fn rollout_path(codex_home: &Path, session_id: &str) -> Option<PathBuf> {
    recent_jsonl(&codex_home.join("sessions"), 4, 0.0)
        .into_iter()
        .filter(|(p, _)| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(session_id))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _)| p)
}

pub fn session_path(paths: &TerminalPaths<'_>, session_id: &str) -> Option<PathBuf> {
    rollout_path(paths.codex_home?, session_id)
}

pub fn saved(paths: &TerminalPaths<'_>, session_id: &str) -> bool {
    session_path(paths, session_id).is_some()
}
