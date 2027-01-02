use std::path::{Path, PathBuf};

use hyprlayer_models::{Harness, PermissionMode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::contract::rules::AgentRule;
use crate::process::{msys_program, sh_quote, sh_quoted_ctl as quoted_ctl};

pub const INLINE_AGENTS_MAX_WIN: usize = 4096;
pub const INLINE_AGENTS_MAX_UNIX: usize = 65_536;

const HELPER_GUARD_TIMEOUT_SECS: u32 = 5;

fn default_parent_mode() -> PermissionMode {
    PermissionMode::Default
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperGuardPolicy {
    pub helper_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default = "default_parent_mode")]
    pub parent_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_delegates: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_skills: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_delegates: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deny_all: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<AgentRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confined_write_roots: Option<Vec<PathBuf>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confined_read_roots: Option<Vec<PathBuf>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_write_paths: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_read_paths: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network_off: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub strict_mcp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<Harness>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperGuardVerdict {
    Allow,
    Ask(String),
    Deny(String),
}

#[derive(Debug, Clone)]
pub struct ResolvedHelper {
    pub name: String,
    pub definition: Map<String, Value>,
    pub guard_policy: Option<HelperGuardPolicy>,
    pub(crate) context_start: Option<usize>,
}

impl ResolvedHelper {
    pub fn context_start(&self) -> Option<usize> {
        self.context_start
    }
}

pub(crate) fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.iter().any(|existing| existing == &item) {
        list.push(item);
    }
}

pub(crate) fn deny_rules_for_dropped(names: &[String], context: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut blocked_all_agents = false;
    for name in names {
        if !name.contains(['(', ')', ',']) {
            push_unique(&mut rules, format!("Agent({name})"));
        } else {
            tracing::warn!(
                "{context}: denying plain Agent tool because blocked helper '{name}' cannot be expressed in Agent(...) and its stub could not be carried"
            );
            blocked_all_agents = true;
        }
    }
    if blocked_all_agents {
        push_unique(&mut rules, "Agent".into());
    }
    rules
}

pub fn inline_agents_limit() -> usize {
    if cfg!(windows) {
        INLINE_AGENTS_MAX_WIN
    } else {
        INLINE_AGENTS_MAX_UNIX
    }
}

pub fn is_windows_batch_command(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

pub fn helper_guard_hook_entry(
    ctl: &Path,
    policy_path: &Path,
    policy: &HelperGuardPolicy,
) -> Value {
    let path_str = policy_path.to_string_lossy();
    let quoted_policy = if cfg!(windows) {
        sh_quote(&msys_program(&path_str))
    } else {
        sh_quote(&path_str)
    };
    let command = format!("{} helper-guard {quoted_policy}", quoted_ctl(ctl));
    let matcher = helper_guard_matcher(policy);
    json!({
        "matcher": matcher,
        "hooks": [{
            "type": "command",
            "command": command,
            "timeout": HELPER_GUARD_TIMEOUT_SECS,
            "onFailure": "block",
        }],
    })
}

fn helper_guard_matcher(policy: &HelperGuardPolicy) -> String {
    if policy.deny_all
        || !policy.rules.is_empty()
        || policy.network_off
        || policy.strict_mcp
        || policy.confined_read_roots.is_some()
        || !policy.protected_read_paths.is_empty()
    {
        return ".*".into();
    }
    let mut parts: Vec<&str> = Vec::new();
    if policy.allowed_delegates.is_some()
        || policy.safe_delegates.is_some()
        || policy.permission_mode.is_some()
    {
        parts.push("Agent|Task");
    }
    if policy.allowed_skills.is_some() {
        parts.push("Skill");
    }
    if policy.confined_write_roots.is_some() || !policy.protected_write_paths.is_empty() {
        parts.push("Write|Edit|MultiEdit|NotebookEdit");
    }
    match policy.permission_mode {
        Some(
            PermissionMode::Plan
            | PermissionMode::DontAsk
            | PermissionMode::Default
            | PermissionMode::Auto,
        ) => {
            parts.push("Bash|PowerShell|Edit|Write|NotebookEdit|mcp__.*");
        }
        Some(PermissionMode::AcceptEdits) => {
            parts.push("Bash|PowerShell|mcp__.*");
        }
        None | Some(PermissionMode::BypassPermissions) => {}
    }
    if parts.is_empty() {
        "Agent|Task".into()
    } else {
        parts.join("|")
    }
}

pub fn attach_guard_hook(def: &mut Map<String, Value>, hook_entry: Value) {
    let hooks = def
        .entry("hooks".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks.is_object() {
        *hooks = Value::Object(Map::new());
    }
    let Some(hooks_obj) = hooks.as_object_mut() else {
        return;
    };
    let pre = hooks_obj
        .entry("PreToolUse".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !pre.is_array() {
        *pre = Value::Array(Vec::new());
    }
    if let Some(arr) = pre.as_array_mut() {
        arr.push(hook_entry);
    }
}

pub fn pack_inline_agents(
    base: &Map<String, Value>,
    helpers: &[(String, Value)],
    max_bytes: usize,
    encoded_len: impl Fn(&str) -> usize,
) -> (Map<String, Value>, Vec<String>) {
    let entries: Vec<(String, Value, Option<usize>)> = helpers
        .iter()
        .map(|(name, val)| (name.clone(), val.clone(), None))
        .collect();
    pack_inline_agents_with_context(base, &entries, max_bytes, encoded_len)
}

struct PackEntry<'a> {
    not_deny: bool,
    name: &'a str,
    val: &'a Value,
    ctx_start: Option<usize>,
    base_approx: usize,
}

struct DeferredContext<'a> {
    name: &'a str,
    val: &'a Value,
    ctx_pos: usize,
}

pub(crate) fn pack_inline_agents_with_context(
    base: &Map<String, Value>,
    helpers: &[(String, Value, Option<usize>)],
    max_bytes: usize,
    encoded_len: impl Fn(&str) -> usize,
) -> (Map<String, Value>, Vec<String>) {
    let mut map = base.clone();
    let mut indexed: Vec<PackEntry<'_>> = helpers
        .iter()
        .map(|(name, val, ctx_start)| {
            let base_approx = prompt_without_context_size(name, val, *ctx_start);
            let is_deny_stub = val
                .as_object()
                .and_then(|o| o.get("tools"))
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
                && val
                    .as_object()
                    .and_then(|o| o.get("description"))
                    .and_then(Value::as_str)
                    == Some("Blocked by Hyprlayer.");
            PackEntry {
                not_deny: !is_deny_stub,
                name: name.as_str(),
                val,
                ctx_start: *ctx_start,
                base_approx,
            }
        })
        .collect();
    indexed.sort_by_key(|e| (e.not_deny, e.base_approx, e.name));

    let mut overflowed = Vec::new();
    let mut deferred_context: Vec<DeferredContext<'_>> = Vec::new();

    for entry in &indexed {
        if let Some(pos) = valid_context_start(entry.val, entry.ctx_start) {
            if insert_base_without_context(
                &mut map,
                entry.name,
                entry.val,
                pos,
                max_bytes,
                &encoded_len,
            ) {
                deferred_context.push(DeferredContext {
                    name: entry.name,
                    val: entry.val,
                    ctx_pos: pos,
                });
            } else {
                map.remove(entry.name);
                overflowed.push(entry.name.to_string());
            }
            continue;
        }
        map.insert(entry.name.to_string(), entry.val.clone());
        let json_text = Value::Object(map.clone()).to_string();
        if encoded_len(&json_text) > max_bytes {
            map.remove(entry.name);
            overflowed.push(entry.name.to_string());
        }
    }

    let total_deferred = deferred_context.len();
    for (pos, item) in deferred_context.into_iter().enumerate() {
        let cur_len = encoded_len(&Value::Object(map.clone()).to_string());
        let remaining = max_bytes.saturating_sub(cur_len);
        let slots_left = (total_deferred - pos).max(1);
        let entry_budget = cur_len
            .saturating_add(remaining / slots_left)
            .min(max_bytes);
        map.insert(item.name.to_string(), item.val.clone());
        let full_len = encoded_len(&Value::Object(map.clone()).to_string());
        if full_len <= entry_budget {
            continue;
        }
        let _ = shrink_context_to_fit(
            &mut map,
            item.name,
            item.val,
            item.ctx_pos,
            entry_budget,
            &encoded_len,
        );
    }

    (map, overflowed)
}

fn valid_context_start(val: &Value, ctx_start: Option<usize>) -> Option<usize> {
    let start = ctx_start?;
    let prompt = val
        .as_object()
        .and_then(|o| o.get("prompt"))
        .and_then(Value::as_str)?;
    (start < prompt.len() && prompt.is_char_boundary(start)).then_some(start)
}

fn prompt_without_context_size(name: &str, val: &Value, ctx_start: Option<usize>) -> usize {
    let raw = name.len() + val.to_string().len() + 4;
    let Some(ctx_pos) = valid_context_start(val, ctx_start) else {
        return raw;
    };
    let prompt_len = val
        .as_object()
        .and_then(|o| o.get("prompt"))
        .and_then(Value::as_str)
        .map_or(0, str::len);
    raw.saturating_sub(prompt_len.saturating_sub(ctx_pos))
}

fn insert_base_without_context(
    map: &mut Map<String, Value>,
    name: &str,
    val: &Value,
    ctx_pos: usize,
    max_bytes: usize,
    encoded_len: &impl Fn(&str) -> usize,
) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let Some(prompt) = obj.get("prompt").and_then(Value::as_str) else {
        return false;
    };
    let base_prompt = &prompt[..ctx_pos];
    let marker = "\n... (truncated)";
    let mut with_marker = obj.clone();
    with_marker.insert(
        "prompt".into(),
        Value::String(format!("{base_prompt}{marker}")),
    );
    map.insert(name.to_string(), Value::Object(with_marker));
    if encoded_len(&Value::Object(map.clone()).to_string()) <= max_bytes {
        return true;
    }
    let mut plain = obj.clone();
    plain.insert("prompt".into(), Value::String(base_prompt.to_string()));
    map.insert(name.to_string(), Value::Object(plain));
    encoded_len(&Value::Object(map.clone()).to_string()) <= max_bytes
}

fn shrink_context_to_fit(
    map: &mut Map<String, Value>,
    name: &str,
    val: &Value,
    ctx_pos: usize,
    max_bytes: usize,
    encoded_len: &impl Fn(&str) -> usize,
) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let Some(prompt) = obj.get("prompt").and_then(Value::as_str) else {
        return false;
    };
    let base_prompt = &prompt[..ctx_pos];
    let ctx_tail = &prompt[ctx_pos..];
    let marker = "\n... (truncated)";

    let try_prompt = |map: &mut Map<String, Value>, candidate: String| -> bool {
        let mut shrunk = obj.clone();
        shrunk.insert("prompt".into(), Value::String(candidate));
        map.insert(name.to_string(), Value::Object(shrunk));
        let json_text = Value::Object(map.clone()).to_string();
        encoded_len(&json_text) <= max_bytes
    };

    if !try_prompt(map, base_prompt.to_string()) {
        return false;
    }

    let mut lo = 0usize;
    let mut hi = ctx_tail.len();
    let mut best = 0usize;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let mut boundary = mid;
        while boundary > 0 && !ctx_tail.is_char_boundary(boundary) {
            boundary -= 1;
        }
        let candidate = if boundary == 0 {
            format!("{base_prompt}{marker}")
        } else {
            format!("{base_prompt}{}{marker}", &ctx_tail[..boundary])
        };
        if try_prompt(map, candidate) {
            best = boundary;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }

    if best > 0 {
        let final_prompt = format!("{base_prompt}{}{marker}", &ctx_tail[..best]);
        let _ = try_prompt(map, final_prompt);
    } else if !try_prompt(map, format!("{base_prompt}{marker}")) {
        let _ = try_prompt(map, base_prompt.to_string());
    }
    true
}
