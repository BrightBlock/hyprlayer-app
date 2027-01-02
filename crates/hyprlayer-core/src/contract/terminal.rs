use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMode {
    Assign,
    ExecMint,
    Capture,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidTurnWait {
    Never,
    LeadingCommand,
    Always,
}

#[derive(Clone, Copy)]
pub struct TerminalSessionSpec {
    pub mode: SessionMode,
    pub fresh: Option<fn(&str) -> Vec<String>>,
    pub resume_by_id: Option<fn(&str) -> Vec<String>>,
    pub resume_latest: &'static [&'static str],
    pub bypass: &'static [&'static str],
    pub model: Option<&'static str>,
    pub permission_mode: Option<&'static str>,
    pub effort: Option<&'static str>,
    pub map_permission_mode: fn(&str) -> Option<&str>,
}

pub trait TerminalLaunchFs {
    fn write_file(&self, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf>;
    fn write_subpath(&self, rel: &Path, bytes: &[u8]) -> std::io::Result<PathBuf>;
    fn link_subpath(&self, rel: &Path, target: &Path) -> std::io::Result<PathBuf>;
}

pub struct TerminalHookInputs<'a> {
    pub engine_id: &'a str,
    pub engine_args: &'a [String],
    pub ctl: &'a Path,
    pub plugin_dir: Option<&'a Path>,
    pub home: &'a Path,
    pub worktree: &'a Path,
    pub identity_env: &'a [(String, String)],
    pub env: &'a [(String, String)],
    pub config_home: &'a Path,
    pub opencode_config: Option<&'a Path>,
    pub mode: PermissionMode,
    pub spawned: bool,
    pub session_permission_mode: Option<&'a str>,
    pub session_bypass: bool,
    pub codex_hooks_supported: bool,
    pub detected_version: Option<[u64; 3]>,
    pub fs: &'a dyn TerminalLaunchFs,
}

pub struct TerminalHooks {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub hyprlayer_mcp: bool,
}

pub struct TerminalPaths<'a> {
    pub home: Option<&'a Path>,
    pub claude_config_dir: Option<&'a Path>,
    pub codex_home: Option<&'a Path>,
    pub worktree: Option<&'a str>,
}

pub struct TerminalSupport {
    pub engine_id: &'static str,
    pub default_command: &'static str,
    pub composer_harness: Option<Harness>,
    pub session: TerminalSessionSpec,
    pub checks_session_on_disk: bool,
    pub carries_stage: bool,
    pub mid_turn_wait: MidTurnWait,
    pub type_leading_command: bool,
    pub idle_needs_quiet_spell: bool,
    pub starting_quiet_spell_ready: bool,
    pub auto_approves_plan_mcp: bool,
    pub screen_read: bool,
    pub reads_task_log: bool,
    pub watches_startup_screen: bool,
    pub supports_remote_app_server: bool,
    pub probes_version_for_hooks: bool,
    pub supports_terminal_helpers: bool,
    pub switches_mode_in_place: bool,
    pub hook_args: fn(&TerminalHookInputs<'_>) -> Option<TerminalHooks>,
    pub capture: fn(&TerminalPaths<'_>, f64, &[String]) -> Option<String>,
    pub saved: fn(&TerminalPaths<'_>, &str) -> bool,
    pub session_path: fn(&TerminalPaths<'_>, &str) -> Option<PathBuf>,
}

impl TerminalSupport {
    pub fn has_bypass(&self) -> bool {
        !self.session.bypass.is_empty()
    }
}

pub(crate) fn owned_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

pub(crate) fn identity_permission_mode(mode: &str) -> Option<&str> {
    Some(mode)
}

pub(crate) fn has_settings_arg(args: &[String]) -> bool {
    args.iter()
        .any(|a| a == "--settings" || a.starts_with("--settings="))
}
