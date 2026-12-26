use std::path::{Component, Path, PathBuf};

use hyprlayer_models::agent::{PermissionMode, Stage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgyPosture {
    pub acp_mode: &'static str,
    pub bypass: bool,
    pub dont_ask: bool,
    pub stage_guard: AgyStageGuard,
}

impl AgyPosture {
    pub fn from_permission_mode(mode: PermissionMode) -> Self {
        match mode {
            PermissionMode::Default => Self {
                acp_mode: "default",
                bypass: false,
                dont_ask: false,
                stage_guard: AgyStageGuard::None,
            },
            PermissionMode::AcceptEdits => Self {
                acp_mode: "accept-edits",
                bypass: false,
                dont_ask: false,
                stage_guard: AgyStageGuard::None,
            },
            PermissionMode::Auto => Self {
                acp_mode: "auto",
                bypass: false,
                dont_ask: false,
                stage_guard: AgyStageGuard::None,
            },
            PermissionMode::Plan => Self {
                acp_mode: "plan",
                bypass: false,
                dont_ask: false,
                stage_guard: AgyStageGuard::None,
            },
            PermissionMode::DontAsk => Self {
                acp_mode: "default",
                bypass: false,
                dont_ask: true,
                stage_guard: AgyStageGuard::None,
            },
            PermissionMode::BypassPermissions => Self {
                acp_mode: "auto",
                bypass: true,
                dont_ask: false,
                stage_guard: AgyStageGuard::None,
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
                bypass: false,
                dont_ask: mode == PermissionMode::DontAsk,
                stage_guard: AgyStageGuard::Validate,
            },
            Stage::Commit => Self {
                acp_mode: match mode {
                    PermissionMode::Plan => "plan",
                    PermissionMode::AcceptEdits
                    | PermissionMode::Auto
                    | PermissionMode::BypassPermissions => "accept-edits",
                    PermissionMode::Default | PermissionMode::DontAsk => "default",
                },
                bypass: false,
                dont_ask: mode == PermissionMode::DontAsk,
                stage_guard: AgyStageGuard::Commit,
            },
            _ => Self::from_permission_mode(mode),
        }
    }

    pub fn needs_hook(&self) -> bool {
        self.stage_guard != AgyStageGuard::None || self.dont_ask
    }

    pub fn needs_relaunch(self, next: Self) -> bool {
        self.bypass != next.bypass
            || self.needs_hook() != next.needs_hook()
            || self.stage_guard != next.stage_guard
            || self.dont_ask != next.dont_ask
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgyGuardPolicy {
    pub stage_guard: AgyStageGuard,
    pub dont_ask: bool,
    pub report_only: bool,
    pub thoughts_roots: Vec<PathBuf>,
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

const HOOK_TIMEOUT_SECS: u32 = 5;
const SHELL_WRAP_LIMIT: usize = 8;

const SHELL_KEYWORDS: &[&str] = &[
    "!", "if", "then", "else", "elif", "do", "while", "until", "{", "}",
];

const SHELL_PREFIXES: &[&str] = &[
    "env", "command", "exec", "nohup", "time", "builtin", "timeout", "gtimeout", "nice", "stdbuf",
    "sudo",
];

const POSIX_SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

pub fn is_hyprlayer_read_mcp(tool_name: &str, args: Option<&Value>) -> bool {
    if let Some(tool) = tool_name.strip_prefix("mcp__hyprlayer__") {
        return inject::READ_TOOLS.contains(&tool);
    }
    if tool_name != "call_mcp_tool" {
        return false;
    }
    let Some(args) = args else {
        return false;
    };
    let server = ["ServerName", "server_name", "serverName"]
        .iter()
        .find_map(|key| args.get(key)?.as_str());
    let tool = ["ToolName", "tool_name", "toolName"]
        .iter()
        .find_map(|key| args.get(key)?.as_str());
    server == Some("hyprlayer") && tool.is_some_and(|name| inject::READ_TOOLS.contains(&name))
}

pub fn evaluate_non_shell_tool(
    policy: &AgyGuardPolicy,
    tool_name: &str,
    args: Option<&Value>,
    cwd: &Path,
) -> GuardVerdict {
    if is_hyprlayer_read_mcp(tool_name, args) {
        return GuardVerdict::Allow;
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
                let target = target_file_arg(args);
                if !target.is_some_and(|path| path_within_roots(path, cwd, &policy.thoughts_roots))
                {
                    return GuardVerdict::Deny(
                        "Validate can only edit thoughts documents, not files in the worktree"
                            .into(),
                    );
                }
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
    if policy.dont_ask && is_mutating_tool(tool_name) {
        return GuardVerdict::ForceAsk(
            "dontAsk mode delegates permission evaluation to the driver".into(),
        );
    }
    GuardVerdict::Allow
}

pub fn evaluate_permission_ask(
    policy: &AgyGuardPolicy,
    tool_name: &str,
    args: Option<&Value>,
    cwd: &Path,
) -> AskAction {
    if is_hyprlayer_read_mcp(tool_name, args) {
        return AskAction::AutoAllow;
    }
    if tool_name == "run_command" {
        if let Some(command) = args
            .and_then(|a| a.get("CommandLine").or_else(|| a.get("command")))
            .and_then(Value::as_str)
            && let Some(reason) = denied_shell_line(policy, command, 0)
        {
            return AskAction::AutoDeny(reason);
        }
    } else if let GuardVerdict::Deny(reason) = evaluate_non_shell_tool(policy, tool_name, args, cwd)
    {
        return AskAction::AutoDeny(reason);
    }
    if policy.dont_ask {
        return AskAction::AutoDeny("Permission denied in dontAsk mode".into());
    }
    AskAction::AskUser
}

pub fn denied_command(policy: &AgyGuardPolicy, program: &str, args: &[&str]) -> Option<String> {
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

fn is_mutating_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "write_file"
            | "write_to_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "run_workflow"
            | "call_mcp_tool"
    )
}

fn target_file_arg(args: Option<&Value>) -> Option<&str> {
    let args = args?;
    ["Path", "TargetFile", "file_path"]
        .iter()
        .find_map(|key| args.get(key)?.as_str())
        .filter(|path| !path.is_empty())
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

fn denied_shell_line(policy: &AgyGuardPolicy, command: &str, depth: usize) -> Option<String> {
    if policy.stage_guard == AgyStageGuard::None || depth > SHELL_WRAP_LIMIT {
        return None;
    }
    let (segments, nested) = split_shell_segments(command);
    for inner in nested {
        if let Some(reason) = denied_shell_line(policy, &inner, depth + 1) {
            return Some(reason);
        }
    }
    for words in segments {
        if let Some(reason) = denied_segment(policy, &words, depth) {
            return Some(reason);
        }
    }
    None
}

fn denied_segment(policy: &AgyGuardPolicy, words: &[String], depth: usize) -> Option<String> {
    if let Some(split) = env_split_string(words)
        && let Some(reason) = denied_shell_line(policy, &split, depth + 1)
    {
        return Some(reason);
    }
    let start = skip_prefixes(words);
    let (program, rest) = words.get(start..)?.split_first()?;
    let base = command_base_name(program);
    let arg_refs: Vec<&str> = rest.iter().map(String::as_str).collect();
    if let Some(reason) = denied_command(policy, &base, &arg_refs) {
        return Some(reason);
    }
    if base == "eval" {
        return denied_shell_line(policy, &rest.join(" "), depth + 1);
    }
    if let Some(inner) = unwrap_shell_wrapper(&base, rest) {
        return denied_shell_line(policy, &inner, depth + 1);
    }
    None
}

fn env_split_string(words: &[String]) -> Option<String> {
    let pos = words.iter().position(|w| command_base_name(w) == "env")?;
    let mut i = pos + 1;
    while let Some(arg) = words.get(i) {
        if arg == "--" {
            return None;
        }
        if arg == "-S" || arg == "--split-string" {
            return words.get(i + 1).cloned();
        }
        if let Some(rest) = arg
            .strip_prefix("--split-string=")
            .or_else(|| arg.strip_prefix("-S").filter(|s| !s.is_empty()))
        {
            return Some(rest.to_string());
        }
        if matches!(arg.as_str(), "-u" | "-C" | "--unset" | "--chdir") {
            i += 2;
        } else if arg.starts_with('-')
            || arg
                .split_once('=')
                .is_some_and(|(name, _)| is_env_name(name))
        {
            i += 1;
        } else {
            return None;
        }
    }
    None
}

fn unwrap_shell_wrapper(base: &str, args: &[String]) -> Option<String> {
    if POSIX_SHELLS.contains(&base) {
        let flag = args
            .iter()
            .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))?;
        return args[flag + 1..]
            .iter()
            .find(|a| !a.starts_with('-'))
            .cloned();
    }
    if base == "cmd" {
        let flag = args
            .iter()
            .position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"))?;
        let tail = &args[flag + 1..];
        return (!tail.is_empty()).then(|| tail.join(" "));
    }
    if matches!(base, "powershell" | "pwsh") {
        let flag = args.iter().position(|a| {
            a.eq_ignore_ascii_case("-c")
                || a.eq_ignore_ascii_case("-command")
                || a.eq_ignore_ascii_case("/c")
                || a.eq_ignore_ascii_case("/command")
        })?;
        let tail = &args[flag + 1..];
        return (!tail.is_empty()).then(|| tail.join(" "));
    }
    None
}

fn skip_prefixes(words: &[String]) -> usize {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        let assignment = word
            .split_once('=')
            .is_some_and(|(name, _)| is_env_name(name));
        if assignment || SHELL_KEYWORDS.contains(&word.as_str()) {
            i += 1;
            continue;
        }
        let base = command_base_name(word);
        if !SHELL_PREFIXES.contains(&base.as_str()) {
            break;
        }
        i += 1;
        match base.as_str() {
            "env" => {
                while let Some(arg) = words.get(i) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(arg.as_str(), "-u" | "-C" | "-S" | "--unset" | "--chdir") {
                        i += 2;
                    } else if arg.starts_with('-')
                        || arg
                            .split_once('=')
                            .is_some_and(|(name, _)| is_env_name(name))
                    {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "timeout" | "gtimeout" => {
                while let Some(arg) = words.get(i) {
                    if matches!(arg.as_str(), "-k" | "-s" | "--kill-after" | "--signal") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        i += 1;
                        break;
                    }
                }
            }
            "nice" => {
                while let Some(arg) = words.get(i) {
                    if matches!(arg.as_str(), "-n" | "--adjustment") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "stdbuf" => {
                while let Some(arg) = words.get(i) {
                    if matches!(
                        arg.as_str(),
                        "-i" | "-o" | "-e" | "--input" | "--output" | "--error"
                    ) {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "sudo" => {
                while let Some(arg) = words.get(i) {
                    if matches!(
                        arg.as_str(),
                        "-u" | "-g" | "-h" | "-p" | "-C" | "-D" | "-R" | "-T" | "-U"
                    ) {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "exec" => {
                while let Some(arg) = words.get(i) {
                    if arg == "-a" {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            _ => {
                while words.get(i).is_some_and(|arg| arg.starts_with('-')) {
                    i += 1;
                }
            }
        }
    }
    i.min(words.len())
}

fn is_env_name(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn split_shell_segments(input: &str) -> (Vec<Vec<String>>, Vec<String>) {
    let chars: Vec<char> = input.chars().collect();
    let mut segments = Vec::new();
    let mut nested = Vec::new();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut has_word = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;

    let flush_word = |words: &mut Vec<String>, current: &mut String, has_word: &mut bool| {
        if *has_word {
            words.push(std::mem::take(current));
            *has_word = false;
        }
    };
    let flush_segment = |segments: &mut Vec<Vec<String>>,
                         words: &mut Vec<String>,
                         current: &mut String,
                         has_word: &mut bool| {
        flush_word(words, current, has_word);
        if !words.is_empty() {
            segments.push(std::mem::take(words));
        }
    };

    while i < chars.len() {
        let c = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
            i += 1;
            continue;
        }
        if in_double {
            match c {
                '"' => {
                    in_double = false;
                    i += 1;
                }
                '\\' if i + 1 < chars.len() => {
                    current.push(chars[i + 1]);
                    i += 2;
                }
                '$' if chars.get(i + 1) == Some(&'(') => {
                    let (body, next) = read_balanced_parens(&chars, i + 2);
                    nested.push(body);
                    i = next;
                }
                '`' => {
                    let (body, next) = read_backtick(&chars, i + 1);
                    nested.push(body);
                    i = next;
                }
                _ => {
                    current.push(c);
                    i += 1;
                }
            }
            continue;
        }
        match c {
            ' ' | '\t' | '\r' => {
                flush_word(&mut words, &mut current, &mut has_word);
                i += 1;
            }
            '\n' | ';' | '|' | '&' => {
                flush_segment(&mut segments, &mut words, &mut current, &mut has_word);
                i += 1;
            }
            '(' => {
                flush_segment(&mut segments, &mut words, &mut current, &mut has_word);
                let (body, next) = read_balanced_parens(&chars, i + 1);
                nested.push(body);
                i = next;
            }
            ')' => {
                flush_segment(&mut segments, &mut words, &mut current, &mut has_word);
                i += 1;
            }
            '\'' => {
                in_single = true;
                has_word = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                has_word = true;
                i += 1;
            }
            '\\' if i + 1 < chars.len() => {
                has_word = true;
                current.push(chars[i + 1]);
                i += 2;
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                has_word = true;
                let (body, next) = read_balanced_parens(&chars, i + 2);
                nested.push(body);
                i = next;
            }
            '`' => {
                has_word = true;
                let (body, next) = read_backtick(&chars, i + 1);
                nested.push(body);
                i = next;
            }
            _ => {
                has_word = true;
                current.push(c);
                i += 1;
            }
        }
    }
    flush_segment(&mut segments, &mut words, &mut current, &mut has_word);
    (segments, nested)
}

fn read_balanced_parens(chars: &[char], start: usize) -> (String, usize) {
    let mut depth = 1usize;
    let mut i = start;
    let mut out = String::new();
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '(' => {
                depth += 1;
                out.push(c);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    (out, i)
}

fn read_backtick(chars: &[char], start: usize) -> (String, usize) {
    let mut i = start;
    let mut out = String::new();
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if c == '`' {
            break;
        }
        if c == '\\' && i < chars.len() {
            out.push(chars[i]);
            i += 1;
        } else {
            out.push(c);
        }
    }
    (out, i)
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

    // WHY: `agy` runs hook commands with cwd at `.agents/`, and ending in `policy.json`
    // (not `"`) keeps Windows `cmd /c` from stripping the quotes around `<ctl>` when paths have spaces.
    let command = format!("{} stage-guard policy.json", quoted_ctl(ctl));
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
