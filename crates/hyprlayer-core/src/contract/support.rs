use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hyprlayer_models::LeadWriteScope;
use hyprlayer_models::agent::{Harness, PermissionMode, Stage};
use serde::{Deserialize, Serialize};

use super::rules::{AgentRuleAction, RuleTarget};
use super::tool_images::{Place, Wanted};
pub use crate::pipeline::StagePrompts;
pub use crate::slash::SlashCommands;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadRemoteControl {
    Supported,
    ShownUnavailable,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeadSignIn {
    InAppFlow,
    TerminalCommand(&'static str),
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadSupport {
    pub min_version: Option<[u64; 3]>,
    pub remote_control: LeadRemoteControl,
    pub sign_in: LeadSignIn,
    pub prompt_notes: Option<&'static str>,
    pub has_dynamic_models: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadGuardConfig {
    pub checkout: PathBuf,
    #[serde(default)]
    pub protected_roots: Vec<PathBuf>,
}

pub type ShellCheck = fn(&str, &mut dyn FnMut(&str, &[&str]) -> Option<String>) -> Option<String>;

pub type LeadAskCheck = fn(
    Harness,
    &LeadGuardConfig,
    Option<&LeadWriteScope>,
    &str,
    Option<&serde_json::Value>,
    &Path,
) -> Option<String>;

pub trait LeadGuardContext {
    fn checkout(&self) -> &std::path::Path;
    fn names_protected_root(&self, command: &str) -> bool;
    fn may_edit(&self, resolved: &std::path::Path, is_symlink_target: bool) -> bool;
    fn may_edit_artifact(
        &self,
        resolved: &std::path::Path,
        artifact_dir: Option<&std::path::Path>,
    ) -> bool;
    fn resolve_path(&self, cwd: &std::path::Path, raw: &str) -> Option<std::path::PathBuf>;
    fn shell_refusal(&self, cwd: &std::path::Path, command: &str) -> Option<String>;
    fn format_refusal(&self, what: &str) -> String;
    fn unreadable_reason(&self) -> &'static str;
}

pub trait StructuredLeadGuard: Sync {
    fn evaluate(&self, ctx: &dyn LeadGuardContext, payload: &serde_json::Value) -> Option<String>;
    fn answer(&self, refusal: Option<&str>) -> String;
    fn watchdog(&self) -> Option<(std::time::Duration, String)>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentLimit<'a> {
    Tools,
    Mcp,
    SkillsPreload,
    RestrictSkills,
    Delegates,
    DelegatesToggle,
    Memory,
    AutoMode,
    NetworkOff {
        is_windows: bool,
    },
    OutsideWorktree {
        is_windows: bool,
        network_off: bool,
    },
    SandboxDefaultMode,
    Rule {
        target: &'a RuleTarget,
        action: AgentRuleAction,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolEnforcement {
    Hidden,
    ByPermission,
    AtCallTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSupport {
    Supported,
    SupportedWith(ToolEnforcement),
    Unsupported {
        ui_label: Option<&'static str>,
        refusal: Option<&'static str>,
    },
}

impl LimitSupport {
    pub const UNSUPPORTED: Self = Self::Unsupported {
        ui_label: None,
        refusal: None,
    };

    pub const fn disabled(ui_label: &'static str) -> Self {
        Self::Unsupported {
            ui_label: Some(ui_label),
            refusal: None,
        }
    }

    pub const fn refused(refusal: &'static str) -> Self {
        Self::Unsupported {
            ui_label: None,
            refusal: Some(refusal),
        }
    }

    pub const fn disabled_and_refused(ui_label: &'static str, refusal: &'static str) -> Self {
        Self::Unsupported {
            ui_label: Some(ui_label),
            refusal: Some(refusal),
        }
    }

    pub fn is_supported(self) -> bool {
        matches!(self, Self::Supported | Self::SupportedWith(_))
    }

    pub fn tool_enforcement(self) -> ToolEnforcement {
        match self {
            Self::SupportedWith(enforcement) => enforcement,
            Self::Supported | Self::Unsupported { .. } => ToolEnforcement::Hidden,
        }
    }

    pub fn ui_label(self) -> Option<&'static str> {
        match self {
            Self::Supported | Self::SupportedWith(_) => None,
            Self::Unsupported { ui_label, .. } => ui_label,
        }
    }

    pub fn refusal(self) -> Option<&'static str> {
        match self {
            Self::Supported | Self::SupportedWith(_) => None,
            Self::Unsupported { refusal, .. } => refusal,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OrphanCheck {
    pub matches: fn(&str, &str) -> bool,
    pub needs_start_time: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellReading {
    pub bash_is_posix_on_windows: bool,
    pub may_be_cmd_on_windows: bool,
    pub cannot_ask_provider: Option<&'static str>,
}

impl ShellReading {
    pub const DEFAULT: Self = Self {
        bash_is_posix_on_windows: false,
        may_be_cmd_on_windows: false,
        cannot_ask_provider: None,
    };
}

#[derive(Debug, PartialEq, Eq)]
pub enum Leftover {
    None,
    Unread(PathBuf),
    Read,
}

#[derive(Debug, Clone, Copy)]
pub struct Transcripts {
    pub leftover: fn(&str, &Path, &Path) -> Leftover,
    pub messages_read: fn(&str, &Path, &Path, &[String]) -> HashSet<String>,
    pub relocate: fn(&Path, &str, &Path) -> std::io::Result<bool>,
}

pub struct Support {
    pub lead: LeadSupport,
    pub limits: fn(AgentLimit<'_>) -> LimitSupport,
    pub hooks: super::hooks::HookSupport,
    pub orphan: OrphanCheck,
    pub prompts: StagePrompts,
    pub slash: SlashCommands,
    pub effort: fn(&str, Option<&str>) -> Option<String>,
    pub transcripts: Option<Transcripts>,
    pub tool_images: Option<fn(&Wanted) -> Vec<Place>>,
    pub mode_in_place: fn(Stage, bool, PermissionMode, PermissionMode) -> bool,
    pub stage_rules: fn(Stage) -> &'static str,
    pub shell_reading: ShellReading,
    pub terminal: super::terminal::TerminalSupport,
}
