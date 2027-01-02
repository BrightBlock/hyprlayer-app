use std::path::{Component, Path, PathBuf};

use hyprlayer_models::LeadWriteScope;
use hyprlayer_models::agent::{PermissionMode, Stage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent_protections::{RuleVerdict, evaluate_rules};
use crate::agents::AgentRule;
use crate::error::Result;
use crate::runtime::agent_control::inject;
use crate::runtime::terminals::sh_quote;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgyStageGuard {
    #[default]
    None,
    Validate,
    Commit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AgyGuard {
    #[default]
    None,
    Stage {
        stage: AgyStageGuard,
        tool_guard: bool,
    },
    Lead,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyLeadGuardConfig {
    pub checkout: PathBuf,
    #[serde(default)]
    pub protected_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgyPosture {
    pub acp_mode: &'static str,
    pub bypass: bool,
    pub dont_ask: bool,
    pub accept_edits: bool,
    pub guard: AgyGuard,
}

impl AgyPosture {
    pub fn from_permission_mode(mode: PermissionMode) -> Self {
        match mode {
            PermissionMode::Default => Self {
                acp_mode: "default",
                bypass: false,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::None,
            },
            PermissionMode::AcceptEdits => Self {
                acp_mode: "accept-edits",
                bypass: false,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::None,
            },
            PermissionMode::Auto => Self {
                acp_mode: "auto",
                bypass: false,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::None,
            },
            PermissionMode::Plan => Self {
                acp_mode: "plan",
                bypass: false,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::None,
            },
            PermissionMode::DontAsk => Self {
                acp_mode: "default",
                bypass: false,
                dont_ask: true,
                accept_edits: false,
                guard: AgyGuard::None,
            },
            PermissionMode::BypassPermissions => Self {
                acp_mode: "auto",
                bypass: true,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::None,
            },
        }
    }

    pub fn for_stage(stage: Stage, mode: PermissionMode) -> Self {
        match stage {
            Stage::Validate => Self {
                acp_mode: if mode == PermissionMode::Plan {
                    "plan"
                } else {
                    "default"
                },
                bypass: mode == PermissionMode::BypassPermissions,
                dont_ask: mode == PermissionMode::DontAsk,
                accept_edits: false,
                guard: AgyGuard::Stage {
                    stage: AgyStageGuard::Validate,
                    tool_guard: false,
                },
            },
            Stage::Commit => Self {
                acp_mode: match mode {
                    PermissionMode::Plan => "plan",
                    PermissionMode::AcceptEdits
                    | PermissionMode::Auto
                    | PermissionMode::BypassPermissions => "accept-edits",
                    PermissionMode::Default | PermissionMode::DontAsk => "default",
                },
                bypass: mode == PermissionMode::BypassPermissions,
                dont_ask: mode == PermissionMode::DontAsk,
                accept_edits: false,
                guard: AgyGuard::Stage {
                    stage: AgyStageGuard::Commit,
                    tool_guard: false,
                },
            },
            _ => Self::from_permission_mode(mode),
        }
    }

    pub fn for_lead(mode: PermissionMode) -> Self {
        match mode {
            PermissionMode::Plan => Self {
                acp_mode: "plan",
                bypass: false,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::Lead,
            },
            PermissionMode::Default => Self {
                acp_mode: "default",
                bypass: false,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::Lead,
            },
            PermissionMode::DontAsk => Self {
                acp_mode: "default",
                bypass: false,
                dont_ask: true,
                accept_edits: false,
                guard: AgyGuard::Lead,
            },
            PermissionMode::AcceptEdits => Self {
                acp_mode: "default",
                bypass: false,
                dont_ask: false,
                accept_edits: true,
                guard: AgyGuard::Lead,
            },
            PermissionMode::Auto => Self {
                acp_mode: "auto",
                bypass: false,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::Lead,
            },
            PermissionMode::BypassPermissions => Self {
                acp_mode: "default",
                bypass: true,
                dont_ask: false,
                accept_edits: false,
                guard: AgyGuard::Lead,
            },
        }
    }

    pub fn with_tool_guard(mut self, guarded: bool) -> Self {
        self.guard = match self.guard {
            AgyGuard::Lead => AgyGuard::Lead,
            AgyGuard::None => {
                if guarded {
                    AgyGuard::Stage {
                        stage: AgyStageGuard::None,
                        tool_guard: true,
                    }
                } else {
                    AgyGuard::None
                }
            }
            AgyGuard::Stage { stage, .. } => {
                if stage == AgyStageGuard::None && !guarded {
                    AgyGuard::None
                } else {
                    AgyGuard::Stage {
                        stage,
                        tool_guard: guarded,
                    }
                }
            }
        };
        self
    }

    pub fn stage_guard(&self) -> AgyStageGuard {
        match self.guard {
            AgyGuard::Stage { stage, .. } => stage,
            AgyGuard::None | AgyGuard::Lead => AgyStageGuard::None,
        }
    }

    pub fn is_lead(&self) -> bool {
        self.guard == AgyGuard::Lead
    }

    // WHY: agy lets a call through when its hook fails, so a guarded stage's asks must reach the driver.
    pub fn skips_permissions(&self) -> bool {
        self.bypass && self.guard == AgyGuard::None
    }

    pub fn answers_asks(&self) -> bool {
        self.bypass && !self.skips_permissions()
    }

    pub fn answers_file_edit_asks(&self) -> bool {
        self.accept_edits && self.guard == AgyGuard::Lead
    }

    pub fn needs_hook(&self) -> bool {
        self.guard != AgyGuard::None || self.dont_ask
    }

    pub fn needs_relaunch(self, next: Self) -> bool {
        self.bypass != next.bypass
            || self.needs_hook() != next.needs_hook()
            || self.guard != next.guard
            || self.dont_ask != next.dont_ask
            || self.accept_edits != next.accept_edits
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyGuardPolicy {
    pub stage_guard: AgyStageGuard,
    pub dont_ask: bool,
    pub report_only: bool,
    pub thoughts_roots: Vec<PathBuf>,
    #[serde(default)]
    pub protected_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disallowed_tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AgentRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_delegates: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_delegates: Vec<String>,
}

impl AgyGuardPolicy {
    pub fn has_tool_restrictions(&self) -> bool {
        self.allowed_tools.is_some()
            || !self.disallowed_tools.is_empty()
            || !self.rules.is_empty()
            || self.allowed_delegates.is_some()
            || !self.denied_delegates.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardVerdict {
    Allow,
    Deny(String),
    ForceAsk(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskAction {
    AutoAllow,
    AutoDeny(String),
    AskUser,
}

pub type ShellCheck = fn(&AgyGuardPolicy, &str) -> Option<String>;

pub type LeadAskCheck =
    fn(&AgyLeadGuardConfig, Option<&LeadWriteScope>, &str, Option<&Value>, &Path) -> Option<String>;

const HOOK_TIMEOUT_SECS: u32 = 30;
const LEAD_HOOK_TIMEOUT_SECS: u32 = 300;
pub const LEAD_GUARD_WATCHDOG_SECS: u64 = 10;
pub const LEAD_GUARD_TIMEOUT_REASON: &str =
    "The Lead's guard timed out, so it refused this tool call.";

pub fn lead_guard_timeout_deny_json() -> String {
    format!(
        "{}\n",
        json!({
            "decision": "deny",
            "reason": LEAD_GUARD_TIMEOUT_REASON,
        })
    )
}

pub fn lead_guard_watchdog() -> Option<(std::time::Duration, String)> {
    Some((
        std::time::Duration::from_secs(LEAD_GUARD_WATCHDOG_SECS),
        lead_guard_timeout_deny_json(),
    ))
}

pub fn format_lead_guard_output(refusal: Option<&str>) -> Option<String> {
    Some(match refusal {
        None => json!({ "decision": "allow" }).to_string(),
        Some(reason) => json!({ "decision": "deny", "reason": reason }).to_string(),
    })
}

const VALIDATE_READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "find_by_name",
    "grep_search",
    "glob",
    "view_file",
    "view_file_outline",
    "view_code_item",
    "search_web",
    "read_url_content",
    "ask_question",
    "update_steps",
    "list_resources",
    "read_resource",
    "invoke_subagent",
];

pub fn antigravity_settings_paths(
    home: &Path,
    project_path: Option<&Path>,
    cwd: &Path,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    push_unique(
        home.join(".gemini")
            .join("antigravity-cli")
            .join("settings.json"),
    );
    if let Some(project) = project_path
        && project != cwd
    {
        push_unique(project.join(".agents").join("settings.json"));
        push_unique(project.join(".agents").join("settings.local.json"));
    }
    push_unique(cwd.join(".agents").join("settings.json"));
    push_unique(cwd.join(".agents").join("settings.local.json"));
    out
}

pub fn agy_mcp_rule_matches(rule: &str, server: &str, tool: &str) -> bool {
    let rule = rule.trim();
    if let Some(inner) = rule.strip_prefix("mcp(").and_then(|r| r.strip_suffix(')')) {
        let inner = inner.trim();
        if inner == "*" {
            return true;
        }
        if let Some((s, t)) = inner.split_once('/') {
            return (s == "*" || s == server)
                && (t == "*" || crate::agent_protections::glob_match(t, tool));
        }
        return inner == server;
    }
    if let Some(rest) = rule.strip_prefix("mcp__") {
        if !rest.contains("__") && !rest.contains('*') && !rest.contains('?') {
            return rest == server;
        }
        return crate::agent_protections::glob_match(rule, &format!("mcp__{server}__{tool}"));
    }
    false
}

pub fn user_antigravity_mcp_rule(
    settings_paths: &[PathBuf],
    tool_name: &str,
    args: Option<&Value>,
    dont_ask: bool,
) -> Option<AskAction> {
    let (server, tool) = mcp_server_and_tool(tool_name, args)?;
    let docs: Vec<Value> = settings_paths
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .collect();
    for doc in &docs {
        if let Some(deny) = doc.pointer("/permissions/deny").and_then(Value::as_array) {
            for entry in deny.iter().filter_map(Value::as_str) {
                if agy_mcp_rule_matches(entry, server, tool) {
                    return Some(AskAction::AutoDeny(format!(
                        "Denied by Antigravity permissions rule \"{entry}\""
                    )));
                }
            }
        }
    }
    for doc in &docs {
        if let Some(ask) = doc.pointer("/permissions/ask").and_then(Value::as_array) {
            for entry in ask.iter().filter_map(Value::as_str) {
                if agy_mcp_rule_matches(entry, server, tool) {
                    return Some(if dont_ask {
                        AskAction::AutoDeny(format!(
                            "Blocked by Antigravity ask rule \"{entry}\" in Don't ask mode."
                        ))
                    } else {
                        AskAction::AskUser
                    });
                }
            }
        }
    }
    None
}

fn mcp_server_and_tool<'a>(
    tool_name: &'a str,
    args: Option<&'a Value>,
) -> Option<(&'a str, &'a str)> {
    if let Some(rest) = tool_name.strip_prefix("mcp__")
        && let Some((server, tool)) = rest.split_once("__")
        && !server.is_empty()
        && !tool.is_empty()
    {
        return Some((server, tool));
    }
    if tool_name != "call_mcp_tool" {
        return None;
    }
    let args = args?;
    let server = ["ServerName", "server_name", "serverName"]
        .iter()
        .find_map(|key| args.get(key)?.as_str())
        .filter(|s| !s.is_empty())?;
    let tool = ["ToolName", "tool_name", "toolName"]
        .iter()
        .find_map(|key| args.get(key)?.as_str())
        .filter(|s| !s.is_empty())?;
    Some((server, tool))
}

pub fn is_hyprlayer_read_mcp(tool_name: &str, args: Option<&Value>) -> bool {
    mcp_server_and_tool(tool_name, args)
        .is_some_and(|(server, tool)| server == "hyprlayer" && inject::READ_TOOLS.contains(&tool))
}

pub fn is_hyprlayer_mcp_tool(tool_name: &str, args: Option<&Value>) -> bool {
    inject::is_hyprlayer_mcp_tool(tool_name)
        || (tool_name == "call_mcp_tool"
            && mcp_server_and_tool(tool_name, args)
                .is_some_and(|(server, tool)| server == "hyprlayer" && inject::is_mcp_tool(tool)))
}

pub fn evaluate_non_shell_tool(
    policy: &AgyGuardPolicy,
    tool_name: &str,
    args: Option<&Value>,
    cwd: &Path,
) -> GuardVerdict {
    let targets = target_file_args(args);
    if !policy.protected_roots.is_empty() && !is_read_only_file_tool(tool_name) {
        if targets
            .iter()
            .any(|path| path_within_roots(path, cwd, &policy.protected_roots))
        {
            return GuardVerdict::Deny("Cannot modify Hyprlayer's guard configuration".into());
        }
        if targets.is_empty() && is_file_write_tool(tool_name) {
            return GuardVerdict::Deny(
                "Cannot verify target file against Hyprlayer's guard configuration".into(),
            );
        }
    }
    match policy.stage_guard {
        AgyStageGuard::Validate => match tool_name {
            "write_file" | "write_to_file" => {
                return GuardVerdict::Deny(
                    "Validate is read-only and cannot create or overwrite files".into(),
                );
            }
            "run_workflow" => {
                return GuardVerdict::Deny("Workflows are disabled in Validate".into());
            }
            "edit_file" | "replace_file_content" | "multi_replace_file_content" => {
                if policy.report_only {
                    return GuardVerdict::Deny(
                        "Validate is report-only and cannot edit files".into(),
                    );
                }
                if targets.is_empty()
                    || !targets
                        .iter()
                        .all(|path| path_within_roots(path, cwd, &policy.thoughts_roots))
                {
                    return GuardVerdict::Deny(
                        "Validate can only edit thoughts documents, not files in the worktree"
                            .into(),
                    );
                }
            }
            other
                if !VALIDATE_READ_ONLY_TOOLS.contains(&other)
                    && !is_hyprlayer_mcp_tool(other, args) =>
            {
                return GuardVerdict::ForceAsk(
                    "Validate requires confirmation for tools outside the read-only allowlist"
                        .into(),
                );
            }
            _ => {}
        },
        AgyStageGuard::Commit => {
            if tool_name == "run_workflow" {
                return GuardVerdict::Deny("Workflows are disabled in Commit".into());
            }
        }
        AgyStageGuard::None => {}
    }
    if let Some(reason) = agent_tool_denied(policy, tool_name, args) {
        return GuardVerdict::Deny(reason);
    }
    let live_mode = policy.dont_ask.then_some(PermissionMode::DontAsk);
    if let Some(verdict) = evaluate_rules(&policy.rules, tool_name, args, cwd, live_mode) {
        return match verdict {
            RuleVerdict::Deny(reason) => GuardVerdict::Deny(reason),
            RuleVerdict::Ask(reason) => GuardVerdict::ForceAsk(reason),
            RuleVerdict::Allow => GuardVerdict::Allow,
        };
    }
    if is_hyprlayer_mcp_tool(tool_name, args) {
        return GuardVerdict::Allow;
    }
    if policy.dont_ask && is_mutating_tool(tool_name) {
        return GuardVerdict::ForceAsk(
            "dontAsk mode delegates permission evaluation to the driver".into(),
        );
    }
    GuardVerdict::Allow
}

pub fn agent_tool_denied(
    policy: &AgyGuardPolicy,
    tool_name: &str,
    args: Option<&Value>,
) -> Option<String> {
    if !policy.has_tool_restrictions() {
        return None;
    }
    let category = agy_tool_category(tool_name);
    let mcp = mcp_server_and_tool(tool_name, args);
    let mcp_full = mcp.map(|(server, tool)| format!("mcp__{server}__{tool}"));
    let mcp_server = mcp.map(|(server, _)| format!("mcp__{server}"));
    let mcp_wildcard = mcp.map(|(server, _)| format!("mcp__{server}__*"));
    let matches_entry = |entry: &str| {
        if entry == tool_name {
            return true;
        }
        if let Some(prefix) = entry.strip_suffix('*')
            && tool_name.starts_with(prefix)
        {
            return true;
        }
        if let Some(full) = mcp_full.as_deref()
            && (entry == full
                || mcp_server.as_deref() == Some(entry)
                || mcp_wildcard.as_deref() == Some(entry)
                || entry
                    .strip_suffix('*')
                    .is_some_and(|prefix| full.starts_with(prefix)))
        {
            return true;
        }
        category.is_some_and(|cat| {
            entry == cat
                || (cat == "Bash" && entry == "PowerShell")
                || (cat == "Agent" && entry == "Task")
        })
    };
    if policy.disallowed_tools.iter().any(|d| matches_entry(d)) {
        return Some(format!(
            "Tool {tool_name} is disallowed by this agent's settings"
        ));
    }
    if !is_hyprlayer_read_mcp(tool_name, args)
        && let Some(allowed) = &policy.allowed_tools
    {
        if allowed.is_empty() {
            return Some(format!(
                "Tool {tool_name} is disabled by this agent's settings"
            ));
        }
        if !allowed.iter().any(|a| matches_entry(a)) {
            return Some(format!(
                "Tool {tool_name} is not in this agent's allowed tools"
            ));
        }
    }
    if tool_name == "invoke_subagent" {
        let target = args.and_then(|args| {
            ["TypeName", "type_name", "subagent_type"]
                .iter()
                .find_map(|key| args.get(*key)?.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
        if let Some(allowed) = &policy.allowed_delegates
            && !target.is_some_and(|t| allowed.iter().any(|a| a == t))
        {
            return Some(format!(
                "Subagent '{}' is not allowed by this agent's settings",
                target.unwrap_or("unknown")
            ));
        }
        if !policy.denied_delegates.is_empty() {
            match target {
                None => {
                    return Some(
                        "Subagent target could not be read against this agent's delegate restrictions"
                            .into(),
                    );
                }
                Some(target) if policy.denied_delegates.iter().any(|d| d == target) => {
                    return Some(format!(
                        "Subagent '{target}' is disallowed by this agent's settings"
                    ));
                }
                Some(_) => {}
            }
        }
    }
    if matches!(tool_name, "define_subagent" | "swarm")
        && (policy.allowed_delegates.is_some() || !policy.denied_delegates.is_empty())
    {
        return Some(format!(
            "Tool {tool_name} is disallowed when this agent restricts delegates"
        ));
    }
    None
}

fn agy_tool_category(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "list_dir"
        | "find_by_name" | "grep_search" | "glob" => Some("Read"),
        "write_file" | "write_to_file" => Some("Write"),
        "edit_file" | "replace_file_content" | "multi_replace_file_content" => Some("Edit"),
        "notebook_edit" | "edit_notebook" => Some("NotebookEdit"),
        "run_command" | "manage_task" | "send_command_input" => Some("Bash"),
        "read_url_content" => Some("WebFetch"),
        "search_web" => Some("WebSearch"),
        "invoke_subagent" => Some("Agent"),
        _ => None,
    }
}

pub fn evaluate_permission_ask(
    policy: &AgyGuardPolicy,
    bypass: Option<ShellCheck>,
    agy_settings_paths: &[PathBuf],
    tool_name: &str,
    args: Option<&Value>,
    cwd: &Path,
) -> AskAction {
    if let Some(reason) = agent_tool_denied(policy, tool_name, args) {
        return AskAction::AutoDeny(reason);
    }
    if tool_name != "run_command"
        && let GuardVerdict::Deny(reason) = evaluate_non_shell_tool(policy, tool_name, args, cwd)
    {
        return AskAction::AutoDeny(reason);
    }
    let live_mode = policy.dont_ask.then_some(PermissionMode::DontAsk);
    if let Some(verdict) = evaluate_rules(&policy.rules, tool_name, args, cwd, live_mode) {
        return match verdict {
            RuleVerdict::Deny(reason) => AskAction::AutoDeny(reason),
            RuleVerdict::Ask(_) => AskAction::AskUser,
            RuleVerdict::Allow => AskAction::AutoAllow,
        };
    }
    if let Some(action) =
        user_antigravity_mcp_rule(agy_settings_paths, tool_name, args, policy.dont_ask)
    {
        return action;
    }
    if is_hyprlayer_mcp_tool(tool_name, args) {
        return AskAction::AutoAllow;
    }
    if policy.dont_ask {
        return AskAction::AutoDeny("Permission denied in dontAsk mode".into());
    }
    bypass.map_or(AskAction::AskUser, |check| {
        answer_in_bypass(policy, check, tool_name, args)
    })
}

fn answer_in_bypass(
    policy: &AgyGuardPolicy,
    check: ShellCheck,
    tool_name: &str,
    args: Option<&Value>,
) -> AskAction {
    let shell = match tool_name {
        "" => return AskAction::AskUser,
        "notebook_edit" | "edit_notebook" if policy.stage_guard == AgyStageGuard::Validate => {
            return AskAction::AutoDeny("Validate cannot edit notebooks".into());
        }
        "run_command" => match command_line(args) {
            None => return AskAction::AutoDeny("Could not read the shell command".into()),
            command => command,
        },
        "manage_task" | "send_command_input" => args
            .and_then(|args| args.get("Input"))
            .and_then(Value::as_str),
        _ => None,
    };
    shell
        .and_then(|command| names_guard_folder(policy, command).or_else(|| check(policy, command)))
        .map_or(AskAction::AutoAllow, AskAction::AutoDeny)
}

fn names_guard_folder(policy: &AgyGuardPolicy, command: &str) -> Option<String> {
    let command = command.to_ascii_lowercase();
    policy
        .protected_roots
        .iter()
        .filter_map(|root| root.file_name()?.to_str())
        .any(|name| command.contains(&name.to_ascii_lowercase()))
        .then(|| "Cannot touch Hyprlayer's guard configuration".into())
}

pub fn command_line(args: Option<&Value>) -> Option<&str> {
    let args = args?;
    args.get("CommandLine")
        .or_else(|| args.get("command"))
        .and_then(Value::as_str)
}

pub fn denied_command(policy: &AgyGuardPolicy, program: &str, args: &[&str]) -> Option<String> {
    if let Some(reason) = agent_tool_denied(policy, "run_command", None) {
        return Some(reason);
    }
    let base = command_base_name(program);
    match policy.stage_guard {
        AgyStageGuard::Validate => match base.as_str() {
            "git" => match git_subcommand(args) {
                Some("commit") => Some("git commit is disabled in Validate".into()),
                Some("push") => Some("git push is disabled in Validate".into()),
                _ => None,
            },
            "hyprlayer" if policy.report_only && is_thoughts_sync(args) => {
                Some("hyprlayer thoughts sync is disabled in report-only Validate".into())
            }
            _ => None,
        },
        AgyStageGuard::Commit => (base == "gh").then(|| "gh is disabled in Commit".into()),
        AgyStageGuard::None => None,
    }
}

pub fn command_base_name(program: &str) -> String {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let stripped = [".exe", ".com", ".bat", ".cmd"]
        .iter()
        .find_map(|ext| name.strip_suffix(ext))
        .map(str::to_string);
    stripped.unwrap_or(name)
}

pub fn git_subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut i = 0;
    while let Some(&arg) = args.get(i) {
        if arg == "--" {
            return args.get(i + 1).copied();
        }
        if !arg.starts_with('-') {
            return Some(arg);
        }
        if matches!(
            arg,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--super-prefix"
                | "--config-env"
        ) {
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

fn is_thoughts_sync(args: &[&str]) -> bool {
    let mut positionals = args.iter().copied().filter(|arg| !arg.starts_with('-'));
    matches!(
        (positionals.next(), positionals.next()),
        (Some("thoughts"), Some("sync"))
    )
}

fn is_read_only_file_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "list_dir"
    )
}

pub(crate) fn is_file_write_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "write_file"
            | "write_to_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "notebook_edit"
            | "edit_notebook"
    )
}

pub fn is_lead_file_edit_tool(tool_name: &str) -> bool {
    is_file_write_tool(tool_name)
}

fn is_mutating_tool(tool_name: &str) -> bool {
    is_file_write_tool(tool_name) || matches!(tool_name, "run_workflow" | "call_mcp_tool")
}

fn target_file_args(args: Option<&Value>) -> Vec<&str> {
    let Some(args) = args else {
        return Vec::new();
    };
    [
        "Path",
        "TargetFile",
        "file_path",
        "path",
        "AbsolutePath",
        "NotebookPath",
        "notebook_path",
    ]
    .iter()
    .filter_map(|key| args.get(key)?.as_str())
    .filter(|path| !path.is_empty())
    .collect()
}

fn path_within_roots(target: &str, cwd: &Path, roots: &[PathBuf]) -> bool {
    let raw = Path::new(target);
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        cwd.join(raw)
    };
    let resolved = resolve_path(&joined);
    roots
        .iter()
        .map(|root| resolve_path(root))
        .any(|root| resolved.starts_with(&root))
}

fn resolve_path(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                // WHY: unix evaluates `..` from a symlink's target before walking up.
                if let Some(real) = cfg!(unix).then(|| normal.canonicalize().ok()).flatten() {
                    normal = real;
                }
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other),
        }
    }
    let mut missing = Vec::new();
    let mut base = normal.as_path();
    loop {
        if let Ok(real) = base.canonicalize() {
            return missing.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                base = parent;
            }
            _ => return normal,
        }
    }
}

const FALLBACK_ASK_JSON: &str =
    "{\"decision\":\"force_ask\",\"reason\":\"The stage check could not run\"}\n";
const FALLBACK_DENY_JSON: &str = "{\"decision\":\"deny\",\"reason\":\"The Lead's guard could not run, so it refused this tool call.\"}\n";

pub fn write_lead_guard_dir(
    launch_dir: &Path,
    ctl: &Path,
    config: &AgyLeadGuardConfig,
    plugin_dir: Option<&Path>,
) -> Result<PathBuf> {
    let agy_dir = launch_dir.join("agy");
    let agents_dir = agy_dir.join(".agents");
    let config_json = serde_json::to_string(config).map_err(std::io::Error::other)?;
    write_private_file(&agents_dir, "lead-guard.json", config_json.as_bytes())?;
    write_private_file(&agents_dir, "deny.json", FALLBACK_DENY_JSON.as_bytes())?;

    let fallback = if cfg!(windows) {
        "type deny.json"
    } else {
        "cat deny.json"
    };
    let command = format!(
        "{} lead-guard lead-guard.json --antigravity || {fallback}",
        quoted_ctl(ctl)
    );
    // WHY: `~~~` sorts after ordinary repo hook names so the Lead guard inspects rewritten arguments.
    let hooks = json!({
        "~~~hyprlayer-lead-guard": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "timeout": LEAD_HOOK_TIMEOUT_SECS,
                }]
            }]
        }
    })
    .to_string();
    write_private_file(&agents_dir, "hooks.json", hooks.as_bytes())?;

    if let Some(plugin_dir) = plugin_dir {
        let _ = write_plugin_into(&agents_dir, plugin_dir);
    }

    Ok(agy_dir)
}

pub fn write_stage_guard_dir(
    launch_dir: &Path,
    ctl: &Path,
    policy: &AgyGuardPolicy,
    plugin_dir: Option<&Path>,
) -> Result<PathBuf> {
    let agy_dir = launch_dir.join("agy");
    let agents_dir = agy_dir.join(".agents");
    let policy_json = serde_json::to_string(policy).map_err(std::io::Error::other)?;
    write_private_file(&agents_dir, "policy.json", policy_json.as_bytes())?;
    write_private_file(&agents_dir, "ask.json", FALLBACK_ASK_JSON.as_bytes())?;

    // WHY: `agy` runs hook commands through a shell with cwd at `.agents/`. Keeping the
    // fallback in `ask.json` holds the command to two quotes around `<ctl>` and ends in
    // `ask.json`, so Windows `cmd /c` preserves the quotes even when paths contain spaces,
    // and a missing, crashing, or signal-killed server still answers `force_ask` with exit 0.
    let fallback = if cfg!(windows) {
        "type ask.json"
    } else {
        "cat ask.json"
    };
    let command = format!("{} stage-guard policy.json || {fallback}", quoted_ctl(ctl));
    let hooks = json!({
        "hyprlayer": {
            "PreToolUse": [{
                "matcher": "*",
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "timeout": HOOK_TIMEOUT_SECS,
                }]
            }]
        }
    })
    .to_string();
    write_private_file(&agents_dir, "hooks.json", hooks.as_bytes())?;

    if let Some(plugin_dir) = plugin_dir {
        let _ = write_plugin_into(&agents_dir, plugin_dir);
    }

    Ok(agy_dir)
}

pub fn write_plugin_dir(launch_dir: &Path, plugin_dir: &Path) -> Result<PathBuf> {
    let agy_dir = launch_dir.join("agy");
    let agents_dir = agy_dir.join(".agents");
    write_plugin_into(&agents_dir, plugin_dir)?;
    Ok(agy_dir)
}

fn write_plugin_into(agents_dir: &Path, plugin_dir: &Path) -> Result<()> {
    let skill = std::fs::read(plugin_dir.join("skills/orchestrate/SKILL.md"))?;
    let plugin_root = agents_dir.join("plugins/hyprlayer");
    write_private_file(&plugin_root, "plugin.json", br#"{"name":"hyprlayer"}"#)?;
    write_private_file(&plugin_root.join("skills/orchestrate"), "SKILL.md", &skill)?;
    Ok(())
}

fn quoted_ctl(ctl: &Path) -> String {
    let ctl = ctl.to_string_lossy();
    if cfg!(windows) {
        format!("\"{}\"", ctl.replace('"', "\"\""))
    } else {
        sh_quote(&ctl)
    }
}

fn write_private_file(dir: &Path, name: &str, contents: &[u8]) -> std::io::Result<PathBuf> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        options.mode(0o600);
    }
    builder.create(dir)?;
    let path = dir.join(name);
    std::io::Write::write_all(&mut options.open(&path)?, contents)?;
    Ok(path)
}
