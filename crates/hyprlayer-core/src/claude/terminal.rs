use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hyprlayer_models::Harness;

use super::helpers::{
    ResolvedHelper, attach_guard_hook, deny_rules_for_dropped, helper_guard_hook_entry,
    inline_agents_limit, pack_inline_agents_with_context,
};
use super::memory::{canonical, project_key};
use crate::contract::terminal::{
    MidTurnWait, SessionMode, TerminalHookInputs, TerminalHooks, TerminalPaths,
    TerminalSessionSpec, TerminalSupport, has_settings_arg, identity_permission_mode, owned_args,
};
use crate::mcp_tools::{MCP_SERVER, mcp_allow_rules, mcp_env};
use crate::pipeline::{self, Stage};
use crate::process::{sh_quote, sh_quoted_ctl};

pub const CLAUDE_HOOK_EVENTS: [&str; 14] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
    // WHY: fires instead of Stop on an API or auth error.
    "StopFailure",
    "SessionEnd",
    "PostModelSwitch",
    // WHY: asks the server instead of reporting, answering the "Switch model?" dialog.
    "PreModelSwitch",
    // WHY: answers with a path.
    "WorktreeCreate",
    "WorktreeRemove",
    "SubagentStop",
];

const HOOK_TIMEOUT_SECS: u32 = 5;
// WHY: sits above the hook command's own 90 s budget.
const WORKTREE_CREATE_TIMEOUT_SECS: u32 = 120;
const PERMISSION_HOLD_TIMEOUT_SECS: u32 = 600;

pub const TERMINAL: TerminalSupport = TerminalSupport {
    engine_id: "claude-code",
    default_command: "claude",
    composer_harness: Some(Harness::Claude),
    session: TerminalSessionSpec {
        mode: SessionMode::Assign,
        fresh: Some(|id| owned_args(&["--session-id", id])),
        resume_by_id: Some(|id| owned_args(&["--resume", id])),
        resume_latest: &["--continue"],
        bypass: &["--dangerously-skip-permissions"],
        model: Some("--model"),
        permission_mode: Some("--permission-mode"),
        effort: Some("--effort"),
        map_permission_mode: identity_permission_mode,
    },
    checks_session_on_disk: true,
    carries_stage: true,
    // WHY: a slash command sent mid-turn can run as plain text.
    mid_turn_wait: MidTurnWait::LeadingCommand,
    type_leading_command: true,
    idle_needs_quiet_spell: false,
    starting_quiet_spell_ready: false,
    auto_approves_plan_mcp: true,
    screen_read: false,
    reads_task_log: true,
    watches_startup_screen: true,
    supports_remote_app_server: false,
    probes_version_for_hooks: false,
    supports_terminal_helpers: true,
    switches_mode_in_place: true,
    hook_args,
    capture,
    saved,
    session_path,
};

pub fn claude_mcp_config(ctl: &Path, identity_env: &[(String, String)]) -> serde_json::Value {
    let env: serde_json::Map<String, serde_json::Value> = mcp_env(identity_env)
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    serde_json::json!({ "mcpServers": { MCP_SERVER: {
        "type": "stdio",
        "command": ctl.to_string_lossy(),
        "args": ["mcp"],
        "env": env,
    } } })
}

pub fn claude_settings(ctl: &Path, with_mcp_allow: bool) -> serde_json::Value {
    let ctl = sh_quoted_ctl(ctl);
    let hooks: serde_json::Map<String, serde_json::Value> = CLAUDE_HOOK_EVENTS
        .iter()
        .map(|event| {
            let hook = serde_json::json!([{ "hooks": [{
                "type": "command",
                "command": format!("{ctl} hook claude {event}"),
                "timeout": match *event {
                    "WorktreeCreate" => WORKTREE_CREATE_TIMEOUT_SECS,
                    "PermissionRequest" => PERMISSION_HOLD_TIMEOUT_SECS,
                    _ => HOOK_TIMEOUT_SECS,
                },
            }] }]);
            (event.to_string(), hook)
        })
        .collect();
    // WHY: replaces the user's statusLine for this launch and runs theirs in turn.
    let status_line =
        serde_json::json!({ "type": "command", "command": format!("{ctl} statusline claude") });
    let mut obj = serde_json::Map::new();
    obj.insert("hooks".into(), serde_json::Value::Object(hooks));
    obj.insert("statusLine".into(), status_line);
    if with_mcp_allow {
        obj.insert(
            "permissions".into(),
            serde_json::json!({ "allow": mcp_allow_rules() }),
        );
    }
    serde_json::Value::Object(obj)
}

pub fn hook_args(input: &TerminalHookInputs<'_>) -> Option<TerminalHooks> {
    if has_settings_arg(input.engine_args) {
        tracing::info!(
            "{} launches unhooked: its args carry their own --settings",
            input.engine_id
        );
        return None;
    }
    let mcp = claude_mcp_config(input.ctl, input.identity_env).to_string();
    let mcp_path = match input.fs.write_file("mcp.json", mcp.as_bytes()) {
        Ok(path) => Some(path),
        Err(e) => {
            tracing::warn!("claude launches without MCP: cannot write its config: {e}");
            None
        }
    };
    let hyprlayer_mcp = mcp_path.is_some();
    let settings = claude_settings(input.ctl, hyprlayer_mcp).to_string();
    let settings = match input.fs.write_file("settings.json", settings.as_bytes()) {
        Ok(path) => path,
        Err(e) => {
            tracing::warn!("claude launches unhooked: cannot write its hook settings: {e}");
            return None;
        }
    };
    // WHY: `--mcp-config` is variadic so our single-value `--settings` must follow it.
    let mut args = mcp_path
        .map(|path| {
            vec![
                "--mcp-config".to_string(),
                path.to_string_lossy().into_owned(),
            ]
        })
        .unwrap_or_default();
    args.extend([
        "--settings".to_string(),
        settings.to_string_lossy().into_owned(),
    ]);
    if let Some(plugin) = input.plugin_dir {
        args.extend([
            "--plugin-dir".to_string(),
            plugin.to_string_lossy().into_owned(),
        ]);
    }
    Some(TerminalHooks {
        args,
        env: Vec::new(),
        hyprlayer_mcp,
    })
}

pub fn capture(_paths: &TerminalPaths<'_>, _after_ms: f64, _exclude: &[String]) -> Option<String> {
    None
}

// WHY: claude --resume looks only under this worktree's project key.
pub fn session_path(paths: &TerminalPaths<'_>, session_id: &str) -> Option<PathBuf> {
    let config_dir = paths.claude_config_dir?;
    let worktree = paths.worktree?;
    let path = config_dir
        .join("projects")
        .join(project_key(&canonical(Path::new(worktree))))
        .join(format!("{session_id}.jsonl"));
    path.exists().then_some(path)
}

pub fn saved(paths: &TerminalPaths<'_>, session_id: &str) -> bool {
    session_path(paths, session_id).is_some()
}

fn stage_tool_lists(stage: Option<Stage>) -> (Vec<String>, Vec<String>) {
    match stage {
        Some(stage) => {
            let policy = pipeline::policy_for(stage);
            // WHY: drops Skill because a terminal ship runs /describe_pr itself.
            let deny: Vec<String> = policy
                .disallowed_tools
                .into_iter()
                .filter(|t| t != "Skill")
                .collect();
            (policy.allowed_tools, deny)
        }
        None => (Vec::new(), Vec::new()),
    }
}

fn push_tool_flags(args: &mut Vec<String>, allowed: &[String], disallowed: &[String]) {
    if !allowed.is_empty() {
        args.push("--allowedTools".to_string());
        args.push(allowed.join(","));
    }
    if !disallowed.is_empty() {
        args.push("--disallowedTools".to_string());
        args.push(disallowed.join(","));
    }
}

pub struct TerminalHelperInputs<'a> {
    pub entries: Vec<ResolvedHelper>,
    pub disallowed_tools: Vec<String>,
    pub worktree: &'a Path,
    pub stage: Option<Stage>,
    pub can_carry_inline_json: bool,
    pub ctl: Option<&'a Path>,
    pub log_ctx: &'a str,
}

pub fn assemble_helper_args(
    input: TerminalHelperInputs<'_>,
    argv: &mut Vec<String>,
    write_policy: &mut dyn FnMut(&str, &[u8]) -> std::io::Result<PathBuf>,
) -> Vec<String> {
    let (allowed, mut disallowed) = stage_tool_lists(input.stage);
    let mut blocked_helper_names: HashSet<String> = HashSet::new();
    for rule in &input.disallowed_tools {
        if let Some(inner) = rule
            .strip_prefix("Agent(")
            .and_then(|s| s.strip_suffix(')'))
        {
            blocked_helper_names.insert(inner.to_string());
        }
    }
    for entry in &input.entries {
        if entry.guard_policy.as_ref().is_some_and(|p| p.deny_all) {
            blocked_helper_names.insert(entry.name.clone());
        }
    }
    disallowed.extend(input.disallowed_tools);

    let log_ctx = input.log_ctx;
    let mut args = Vec::new();
    let need_merge = !input.entries.is_empty() || !blocked_helper_names.is_empty();
    let user_agents_arg = if need_merge && has_agents_arg(argv) {
        take_user_agents_arg(argv, input.worktree)
    } else {
        UserAgentsArg::Absent
    };
    let mut user_agents = match user_agents_arg {
        UserAgentsArg::Absent => serde_json::Map::new(),
        UserAgentsArg::Parsed(map) => map,
        UserAgentsArg::Unreadable => {
            let dropped: Vec<String> = input.entries.into_iter().map(|h| h.name).collect();
            if !dropped.is_empty() {
                tracing::warn!(
                    "{log_ctx}: denied {} helper(s) because the user's --agents argument could not be read: {}",
                    dropped.len(),
                    dropped.join(", ")
                );
                disallowed.extend(deny_rules_for_dropped(&dropped, log_ctx));
            }
            push_tool_flags(&mut args, &allowed, &disallowed);
            return args;
        }
    };
    user_agents.retain(|name, _| !blocked_helper_names.contains(name));

    if !input.entries.is_empty() || !user_agents.is_empty() {
        let pack = PackTerminalHelpers {
            entries: input.entries,
            user_agents,
            can_carry_inline_json: input.can_carry_inline_json,
            ctl: input.ctl,
            log_ctx,
        };
        pack_terminal_helpers(pack, &mut disallowed, &mut args, write_policy);
    }

    push_tool_flags(&mut args, &allowed, &disallowed);
    args
}

struct PackTerminalHelpers<'a> {
    entries: Vec<ResolvedHelper>,
    user_agents: serde_json::Map<String, serde_json::Value>,
    can_carry_inline_json: bool,
    ctl: Option<&'a Path>,
    log_ctx: &'a str,
}

fn pack_terminal_helpers(
    pack: PackTerminalHelpers<'_>,
    disallowed: &mut Vec<String>,
    args: &mut Vec<String>,
    write_policy: &mut dyn FnMut(&str, &[u8]) -> std::io::Result<PathBuf>,
) {
    let PackTerminalHelpers {
        entries,
        user_agents,
        can_carry_inline_json,
        ctl,
        log_ctx,
    } = pack;
    if !can_carry_inline_json {
        let dropped: Vec<String> = entries.into_iter().map(|h| h.name).collect();
        if !dropped.is_empty() {
            tracing::warn!(
                "{log_ctx}: denied {} helper(s) because the Windows command launcher cannot carry inline --agents JSON safely: {}",
                dropped.len(),
                dropped.join(", ")
            );
            disallowed.extend(deny_rules_for_dropped(&dropped, log_ctx));
        }
        if !user_agents.is_empty() {
            args.push("--agents".to_string());
            args.push(serde_json::Value::Object(user_agents).to_string());
        }
        return;
    }

    let mut prepared = Vec::new();
    for (idx, helper) in entries.into_iter().enumerate() {
        let is_deny_stub = helper.guard_policy.as_ref().is_some_and(|p| p.deny_all);
        if !is_deny_stub && user_agents.contains_key(&helper.name) {
            continue;
        }
        let ctx_start = helper.context_start();
        let mut def = helper.definition;
        if let Some(mut policy) = helper.guard_policy {
            if let Some(safe) = policy.safe_delegates.as_mut() {
                safe.retain(|name| !user_agents.contains_key(name));
            }
            let Some(ctl_path) = ctl else {
                disallowed.extend(deny_rules_for_dropped(
                    std::slice::from_ref(&helper.name),
                    log_ctx,
                ));
                continue;
            };
            let policy_json = serde_json::to_string(&policy).unwrap_or_default();
            match write_policy(&format!("helper-guard-{idx}.json"), policy_json.as_bytes()) {
                Ok(policy_path) => {
                    let entry = helper_guard_hook_entry(ctl_path, &policy_path, &policy);
                    attach_guard_hook(&mut def, entry);
                }
                Err(e) => {
                    tracing::warn!(
                        "{log_ctx}: denied helper '{}' because its guard policy could not be written: {e}",
                        helper.name
                    );
                    disallowed.extend(deny_rules_for_dropped(
                        std::slice::from_ref(&helper.name),
                        log_ctx,
                    ));
                    continue;
                }
            }
        }
        prepared.push((helper.name, serde_json::Value::Object(def), ctx_start));
    }

    let (packed, overflowed) =
        pack_inline_agents_with_context(&user_agents, &prepared, inline_agents_limit(), |json| {
            if cfg!(windows) {
                json.len()
            } else {
                sh_quote(json).len()
            }
        });
    if !overflowed.is_empty() {
        tracing::warn!(
            "{log_ctx}: denied {} helper(s) that exceeded inline --agents limit: {}",
            overflowed.len(),
            overflowed.join(", ")
        );
        disallowed.extend(deny_rules_for_dropped(&overflowed, log_ctx));
    }
    if !packed.is_empty() {
        args.push("--agents".to_string());
        args.push(serde_json::Value::Object(packed).to_string());
    }
}

enum UserAgentsArg {
    Absent,
    Parsed(serde_json::Map<String, serde_json::Value>),
    Unreadable,
}

pub(crate) fn has_agents_arg(argv: &[String]) -> bool {
    argv.iter()
        .any(|a| a == "--agents" || a.starts_with("--agents="))
}

fn take_user_agents_arg(argv: &mut Vec<String>, cwd: &Path) -> UserAgentsArg {
    let mut last_raw: Option<String> = None;
    let mut dangling = false;
    let mut kept = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--agents" {
            if i + 1 < argv.len() {
                last_raw = Some(argv[i + 1].clone());
                dangling = false;
                i += 2;
            } else {
                dangling = true;
                i += 1;
            }
        } else if let Some(val) = argv[i].strip_prefix("--agents=") {
            last_raw = Some(val.to_string());
            dangling = false;
            i += 1;
        } else {
            kept.push(argv[i].clone());
            i += 1;
        }
    }
    if dangling {
        return UserAgentsArg::Unreadable;
    }
    let Some(raw) = last_raw else {
        return UserAgentsArg::Absent;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return UserAgentsArg::Unreadable;
    }
    let parsed = if trimmed.starts_with('{') {
        serde_json::from_str::<serde_json::Value>(trimmed).ok()
    } else {
        let p = Path::new(trimmed);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        std::fs::metadata(&resolved)
            .ok()
            .filter(|m| m.is_file())
            .and_then(|_| std::fs::read_to_string(&resolved).ok())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    };
    let Some(obj) = parsed.and_then(|v| v.as_object().cloned()) else {
        return UserAgentsArg::Unreadable;
    };
    *argv = kept;
    UserAgentsArg::Parsed(obj)
}
