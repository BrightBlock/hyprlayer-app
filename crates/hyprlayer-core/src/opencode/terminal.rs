use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode};

use super::permissions::{config_files, hyprlayer_mcp_rules, spawn_rules};
use super::runtime::flags_with_todo;
use crate::contract::terminal::{
    MidTurnWait, SessionMode, TerminalHookInputs, TerminalHooks, TerminalPaths,
    TerminalSessionSpec, TerminalSupport, identity_permission_mode, owned_args,
};
use crate::mcp_tools::{MCP_SERVER, mcp_env};

// WHY: opencode's shared background service starts without this launch's identity, config or plugin.
pub const OPENCODE_STANDALONE: &str = "--standalone";
pub const OPENCODE_PLUGIN_PACKAGE: &str =
    r#"{"name":"hyprlayer","version":"1.0.0","type":"module","main":"index.js"}"#;

pub const TERMINAL: TerminalSupport = TerminalSupport {
    engine_id: "opencode",
    default_command: "opencode",
    composer_harness: Some(Harness::Opencode),
    session: TerminalSessionSpec {
        mode: SessionMode::Capture,
        fresh: None,
        resume_by_id: Some(|id| owned_args(&["--session", id])),
        resume_latest: &["--continue"],
        bypass: &["--auto"],
        model: None,
        permission_mode: None,
        effort: None,
        map_permission_mode: identity_permission_mode,
    },
    checks_session_on_disk: false,
    carries_stage: false,
    mid_turn_wait: MidTurnWait::Never,
    type_leading_command: false,
    // WHY: opencode's plugin idles it before the TUI has drawn.
    idle_needs_quiet_spell: true,
    starting_quiet_spell_ready: false,
    auto_approves_plan_mcp: false,
    screen_read: false,
    reads_task_log: false,
    watches_startup_screen: false,
    supports_remote_app_server: false,
    probes_version_for_hooks: false,
    supports_terminal_helpers: false,
    switches_mode_in_place: false,
    hook_args,
    capture,
    saved,
    session_path,
};

pub fn opencode_plugin(ctl: &Path) -> String {
    let ctl = serde_json::Value::from(ctl.to_string_lossy()).to_string();
    include_str!("opencode_plugin.js").replace("__HYPRLAYER_CTL__", &ctl)
}

pub fn opencode_config_content(
    existing: Option<&str>,
    plugin_dir: &Path,
    ctl: &Path,
    identity_env: &[(String, String)],
    read_only: bool,
    permissions: Vec<serde_json::Value>,
) -> String {
    let mut config = existing
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    if !permissions.is_empty() {
        let listed = &mut config["permissions"];
        if !listed.is_array() {
            *listed = serde_json::json!([]);
        }
        // WHY: permission rules go last so they come after the user's.
        if let Some(list) = listed.as_array_mut() {
            list.extend(permissions);
        }
    }
    let environment: serde_json::Map<String, serde_json::Value> = mcp_env(identity_env)
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    let command = [ctl.to_string_lossy().into_owned(), "mcp".into()]
        .into_iter()
        .chain(read_only.then(|| "--read-only".to_string()))
        .collect::<Vec<_>>();
    let plugins = &mut config["plugins"];
    if !plugins.is_array() {
        *plugins = serde_json::json!([]);
    }
    if let Some(list) = plugins.as_array_mut() {
        list.push(plugin_dir.to_string_lossy().into_owned().into());
    }
    let mcp = &mut config["mcp"];
    if !mcp.is_object() {
        *mcp = serde_json::json!({});
    }
    mcp[MCP_SERVER] = serde_json::json!({
        "type": "local",
        "command": command,
        "environment": environment,
    });
    config.to_string()
}

pub fn hook_args(input: &TerminalHookInputs<'_>) -> Option<TerminalHooks> {
    if input
        .engine_args
        .iter()
        .any(|a| a == "--server" || a.starts_with("--server="))
    {
        tracing::info!("opencode launches unhooked: its args name a server of their own");
        return None;
    }
    let written = input
        .fs
        .write_subpath(
            Path::new("opencode/plugin/package.json"),
            OPENCODE_PLUGIN_PACKAGE.as_bytes(),
        )
        .and_then(|_| {
            input.fs.write_subpath(
                Path::new("opencode/plugin/index.js"),
                opencode_plugin(input.ctl).as_bytes(),
            )
        });
    let plugin_dir = match written {
        Ok(path) => path.parent()?.to_path_buf(),
        Err(e) => {
            tracing::warn!("opencode launches unhooked: cannot write its plugin: {e}");
            return None;
        }
    };
    let existing = |key: &str| {
        input
            .env
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let files = config_files(
        input.config_home,
        input.opencode_config.map(Path::to_path_buf),
        input.worktree,
    );
    let inline = existing("OPENCODE_CONFIG_CONTENT");
    let mut permissions = if input.spawned {
        spawn_rules(input.mode, &files, inline)
    } else {
        Vec::new()
    };
    permissions.extend(hyprlayer_mcp_rules(&files, inline));
    let config = opencode_config_content(
        inline,
        &plugin_dir,
        input.ctl,
        input.identity_env,
        input.mode != PermissionMode::BypassPermissions,
        permissions,
    );
    // WHY: the todo tool fills Tasks and is off by default.
    let flags = flags_with_todo(existing("OPENCODE_FLAGS"));
    Some(TerminalHooks {
        args: vec![OPENCODE_STANDALONE.to_string()],
        env: vec![
            ("OPENCODE_CONFIG_CONTENT".into(), config),
            ("OPENCODE_FLAGS".into(), flags),
        ],
        hyprlayer_mcp: true,
    })
}

pub fn capture(_paths: &TerminalPaths<'_>, _after_ms: f64, _exclude: &[String]) -> Option<String> {
    None
}

pub fn session_path(_paths: &TerminalPaths<'_>, _session_id: &str) -> Option<PathBuf> {
    None
}

pub fn saved(_paths: &TerminalPaths<'_>, _session_id: &str) -> bool {
    false
}
